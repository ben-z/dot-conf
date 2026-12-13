use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::tempdir;

fn write_file(path: &Path, contents: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, contents).unwrap();
}

fn dot_conf_with_home(home: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_dot-conf"));
    command
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env_remove("HOMEDRIVE")
        .env_remove("HOMEPATH")
        .env_remove("RUST_LOG");
    command
}

fn current_test_hostname() -> String {
    hostname::get().unwrap().into_string().unwrap()
}

fn short_hostname(hostname: &str) -> &str {
    hostname
        .split_once('.')
        .map_or(hostname, |(short, _)| short)
}

fn non_matching_hostname(hostname: &str) -> String {
    let short = short_hostname(hostname);
    let candidate = "dot-conf-unmatched-host";
    if candidate.eq_ignore_ascii_case(hostname) || candidate.eq_ignore_ascii_case(short) {
        "dot-conf-unmatched-host-2".to_string()
    } else {
        candidate.to_string()
    }
}

fn assert_success(output: &Output) {
    assert!(
        output.status.success(),
        "expected success\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn assert_failure(output: &Output) {
    assert!(
        !output.status.success(),
        "expected failure\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn prints_version_with_long_flag() {
    let output = Command::new(env!("CARGO_BIN_EXE_dot-conf"))
        .arg("--version")
        .output()
        .unwrap();

    assert_success(&output);
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        format!("dot-conf {}\n", env!("CARGO_PKG_VERSION"))
    );
    assert!(output.stderr.is_empty());
}

#[test]
fn prints_version_with_short_flag() {
    let output = Command::new(env!("CARGO_BIN_EXE_dot-conf"))
        .arg("-V")
        .output()
        .unwrap();

    assert_success(&output);
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        format!("dot-conf {}\n", env!("CARGO_PKG_VERSION"))
    );
    assert!(output.stderr.is_empty());
}

#[test]
fn dry_run_reports_changes_without_mutating_files() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    let home = root.join("home");
    let cfg_dir = root.join("cfg");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&cfg_dir).unwrap();

    write_file(&cfg_dir.join(".vimrc"), "new");
    write_file(&home.join(".vimrc"), "old");
    let yaml = cfg_dir.join("config.yaml");
    fs::write(
        &yaml,
        r#"backup_directory: ~/.config/backup
symlinks:
  .vimrc: ~/.vimrc
"#,
    )
    .unwrap();

    let output = dot_conf_with_home(&home)
        .arg("--dry-run")
        .arg(&yaml)
        .output()
        .unwrap();

    assert_success(&output);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("Dry run: no files will be changed."));
    assert!(stdout.contains("[user] replace file"));
    assert!(stdout.contains("backup directory:"));
    assert_eq!(fs::read_to_string(home.join(".vimrc")).unwrap(), "old");
    assert!(!home.join(".config/backup").exists());
}

#[test]
fn dry_run_does_not_report_sudo_for_host_skipped_system_links() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    let home = root.join("home");
    let cfg_dir = root.join("cfg");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&cfg_dir).unwrap();

    let non_matching_host = non_matching_hostname(&current_test_hostname());
    write_file(&cfg_dir.join(".vimrc"), "user");
    write_file(&cfg_dir.join(".sysrc"), "sys");
    let yaml = cfg_dir.join("config.yaml");
    fs::write(
        &yaml,
        format!(
            r#"backup_directory: ~/.config/backup
symlinks:
  .vimrc: ~/.vimrc
sys_symlinks:
  .sysrc:
    destinations: /tmp/dot-conf-host-skipped-sysrc
    host: {non_matching_host}
"#
        ),
    )
    .unwrap();

    let output = dot_conf_with_home(&home)
        .arg("--dry-run")
        .arg(&yaml)
        .output()
        .unwrap();

    assert_success(&output);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(!stdout.contains("sudo"));
    assert!(stdout.contains("[user] create"));
    assert!(!stdout.contains("[system]"));
}

#[test]
fn all_scope_applies_user_links_without_sudo_when_system_links_are_host_skipped() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    let home = root.join("home");
    let cfg_dir = root.join("cfg");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&cfg_dir).unwrap();

    let non_matching_host = non_matching_hostname(&current_test_hostname());
    write_file(&cfg_dir.join(".vimrc"), "user");
    write_file(&cfg_dir.join(".sysrc"), "sys");
    let yaml = cfg_dir.join("config.yaml");
    fs::write(
        &yaml,
        format!(
            r#"backup_directory: ~/.config/backup
symlinks:
  .vimrc: ~/.vimrc
sys_symlinks:
  .sysrc:
    destinations: /tmp/dot-conf-host-skipped-sysrc
    host: {non_matching_host}
"#
        ),
    )
    .unwrap();

    let output = dot_conf_with_home(&home).arg(&yaml).output().unwrap();

    assert_success(&output);
    assert!(home.join(".vimrc").is_symlink());
}

#[test]
fn missing_source_fails_with_actionable_error() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    let home = root.join("home");
    let cfg_dir = root.join("cfg");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&cfg_dir).unwrap();

    let yaml = cfg_dir.join("config.yaml");
    fs::write(
        &yaml,
        r#"backup_directory: ~/.config/backup
symlinks:
  .missing: ~/.missing
"#,
    )
    .unwrap();

    let output = dot_conf_with_home(&home).arg(&yaml).output().unwrap();

    assert_failure(&output);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("source missing:"));
}

#[test]
fn invalid_later_config_does_not_apply_earlier_config() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    let home = root.join("home");
    let cfg_dir = root.join("cfg");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&cfg_dir).unwrap();

    write_file(&cfg_dir.join(".vimrc"), "new");
    let valid_yaml = cfg_dir.join("valid.yaml");
    fs::write(
        &valid_yaml,
        r#"backup_directory: ~/.config/backup
symlinks:
  .vimrc: ~/.vimrc
"#,
    )
    .unwrap();
    let invalid_yaml = cfg_dir.join("invalid.yaml");
    fs::write(
        &invalid_yaml,
        r#"backup_directory: ~/.config/backup
backup_dir: ~/.config/misspelled
"#,
    )
    .unwrap();

    let output = dot_conf_with_home(&home)
        .arg(&valid_yaml)
        .arg(&invalid_yaml)
        .output()
        .unwrap();

    assert_failure(&output);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("unknown field"));
    assert!(!home.join(".vimrc").exists());
}

#[test]
fn dry_run_fails_when_create_destination_parent_is_invalid() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    let home = root.join("home");
    let cfg_dir = root.join("cfg");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&cfg_dir).unwrap();

    write_file(&cfg_dir.join(".vimrc"), "new");
    write_file(&home.join("blocked"), "not a directory");
    let yaml = cfg_dir.join("config.yaml");
    fs::write(
        &yaml,
        format!(
            "backup_directory: ~/.config/backup\nsymlinks:\n  .vimrc: {}\n",
            home.join("blocked/.vimrc").display()
        ),
    )
    .unwrap();

    let output = dot_conf_with_home(&home)
        .arg("--dry-run")
        .arg(&yaml)
        .output()
        .unwrap();

    assert_failure(&output);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("[user] blocked"));
    assert!(stdout.contains("destination parent"));
    assert!(!home.join(".config/backup").exists());
}

#[test]
fn dry_run_fails_when_backup_directory_is_invalid() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    let home = root.join("home");
    let cfg_dir = root.join("cfg");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&cfg_dir).unwrap();

    write_file(&cfg_dir.join(".vimrc"), "new");
    write_file(&home.join(".vimrc"), "old");
    write_file(&home.join("blocked"), "not a directory");
    let yaml = cfg_dir.join("config.yaml");
    fs::write(
        &yaml,
        format!(
            "backup_directory: {}\nsymlinks:\n  .vimrc: ~/.vimrc\n",
            home.join("blocked/backup").display()
        ),
    )
    .unwrap();

    let output = dot_conf_with_home(&home)
        .arg("--dry-run")
        .arg(&yaml)
        .output()
        .unwrap();

    assert_failure(&output);
    let diagnostic = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(diagnostic.contains("blocked"));
    assert_eq!(fs::read_to_string(home.join(".vimrc")).unwrap(), "old");
}

#[cfg(unix)]
#[test]
fn dry_run_accepts_symlinked_backup_directory() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    let home = root.join("home");
    let cfg_dir = root.join("cfg");
    let real_backup = home.join("real-backup");
    let backup_link = home.join("backup-link");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&cfg_dir).unwrap();
    fs::create_dir_all(&real_backup).unwrap();
    std::os::unix::fs::symlink(&real_backup, &backup_link).unwrap();

    write_file(&cfg_dir.join(".vimrc"), "new");
    write_file(&home.join(".vimrc"), "old");
    let yaml = cfg_dir.join("config.yaml");
    fs::write(
        &yaml,
        format!(
            "backup_directory: {}\nsymlinks:\n  .vimrc: ~/.vimrc\n",
            backup_link.display()
        ),
    )
    .unwrap();

    let output = dot_conf_with_home(&home)
        .arg("--dry-run")
        .arg(&yaml)
        .output()
        .unwrap();

    assert_success(&output);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("[user] replace file"));
    assert!(!stdout.contains("[user] blocked"));
    assert_eq!(fs::read_to_string(home.join(".vimrc")).unwrap(), "old");
}

#[cfg(unix)]
#[test]
fn dry_run_fails_when_backup_directory_lacks_search_permission() {
    use std::os::unix::fs::PermissionsExt;

    if unsafe { libc::geteuid() } == 0 {
        return;
    }

    let tmp = tempdir().unwrap();
    let root = tmp.path();
    let home = root.join("home");
    let cfg_dir = root.join("cfg");
    let backup_dir = home.join("backup");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&cfg_dir).unwrap();
    fs::create_dir_all(&backup_dir).unwrap();
    fs::set_permissions(&backup_dir, fs::Permissions::from_mode(0o200)).unwrap();

    write_file(&cfg_dir.join(".vimrc"), "new");
    write_file(&home.join(".vimrc"), "old");
    let yaml = cfg_dir.join("config.yaml");
    fs::write(
        &yaml,
        format!(
            "backup_directory: {}\nsymlinks:\n  .vimrc: ~/.vimrc\n",
            backup_dir.display()
        ),
    )
    .unwrap();

    let output = dot_conf_with_home(&home)
        .arg("--dry-run")
        .arg(&yaml)
        .output()
        .unwrap();
    fs::set_permissions(&backup_dir, fs::Permissions::from_mode(0o700)).unwrap();

    assert_failure(&output);
    let diagnostic = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(diagnostic.contains("backup directory"));
    assert_eq!(fs::read_to_string(home.join(".vimrc")).unwrap(), "old");
}

#[test]
fn no_arguments_teaches_the_preview_and_apply_workflow() {
    let output = Command::new(env!("CARGO_BIN_EXE_dot-conf"))
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    let help = String::from_utf8_lossy(&output.stderr);
    for example in ["--init", "dot-conf -n", "dot-conf -v", "--check"] {
        assert!(help.contains(example), "{help}");
    }
}

#[test]
fn init_creates_a_safe_config_once_and_conflicts_with_planning_options() {
    let tmp = tempdir().unwrap();
    let home = tmp.path();
    let run = |args: &[&str]| {
        dot_conf_with_home(home)
            .current_dir(home)
            .args(args)
            .output()
            .unwrap()
    };
    for option in [
        "--check",
        "--dry-run",
        "--json",
        "--user-only",
        "--sys-only",
    ] {
        let output = run(&["--init", option]);
        assert_eq!(output.status.code(), Some(2));
        assert!(!home.join("dot-conf.yaml").exists());
    }
    assert_success(&run(&["--init"]));
    let generated = fs::read_to_string(home.join("dot-conf.yaml")).unwrap();
    assert!(generated.contains("backup_directory:"));
    assert!(generated.contains("symlinks:"));
    assert_success(&run(&["-n", "dot-conf.yaml"]));
    assert_success(&run(&["dot-conf.yaml"]));
    assert_eq!(fs::read_dir(home).unwrap().count(), 1);
    write_file(&home.join("dot-conf.yaml"), "keep this");
    let output = run(&["--init"]);
    assert_failure(&output);
    assert!(String::from_utf8_lossy(&output.stderr).contains("dot-conf.yaml"));
    assert_eq!(
        fs::read_to_string(home.join("dot-conf.yaml")).unwrap(),
        "keep this"
    );
    let custom = run(&["--init", "my links.yaml"]);
    assert_success(&custom);
    assert!(String::from_utf8_lossy(&custom.stderr).contains("dot-conf --dry-run 'my links.yaml'"));
    assert!(home.join("my links.yaml").is_file());
}

#[cfg(unix)]
#[test]
fn init_wont_follow_an_existing_or_dangling_symlink() {
    let tmp = tempdir().unwrap();
    let home = tmp.path();
    for name in ["exists", "absent"] {
        let target = home.join(name);
        if name == "exists" {
            write_file(&target, "preserve");
        }
        let alias = home.join(format!("{name}.yaml"));
        std::os::unix::fs::symlink(&target, &alias).unwrap();
        let output = dot_conf_with_home(home)
            .arg("--init")
            .arg(&alias)
            .output()
            .unwrap();
        assert_failure(&output);
        assert!(alias.is_symlink());
        if name == "exists" {
            assert_eq!(fs::read_to_string(&target).unwrap(), "preserve");
        } else {
            assert!(!target.exists());
        }
    }
}

#[test]
fn check_and_json_are_read_only_and_track_changes_in_application_order() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    let run = |args: &[&str]| {
        dot_conf_with_home(root)
            .current_dir(root)
            .args(args)
            .args(["user.yaml", "system.yaml"])
            .output()
            .unwrap()
    };
    write_file(&root.join("source"), "new");
    write_file(&root.join("user"), "old");
    write_file(&root.join("user.yaml"), &format!(
        "backup_directory: backups\nsymlinks:\n  source: [user, 'another file']\n  elsewhere: {{host: {}, destinations: [skip1, skip2]}}\n",
        non_matching_hostname(&current_test_hostname())
    ));
    write_file(
        &root.join("system.yaml"),
        "backup_directory: backups\nsys_symlinks:\n  source: system\n",
    );

    let preview = run(&["-n"]);
    assert_success(&preview);
    let text = String::from_utf8_lossy(&preview.stdout);
    assert!(text.find("[system] create").unwrap() < text.find("[user] replace").unwrap());
    assert!(
        text.contains("Summary: 2 to create, 1 to back up and replace, 2 skipped by host"),
        "{text}"
    );
    assert!(!text.contains('\x1b'));
    let verbose = run(&["-nv"]);
    assert!(String::from_utf8_lossy(&verbose.stdout).contains("elsewhere"));
    let quiet = run(&["--check", "-q"]);
    assert_eq!(quiet.status.code(), Some(3));
    assert!(quiet.stdout.is_empty() && quiet.stderr.is_empty());
    for args in [
        &["--json"][..],
        &["--check", "--json"][..],
        &["--json", "--dry-run"][..],
    ] {
        let output = run(args);
        assert_eq!(
            output.status.code(),
            Some(if args.contains(&"--check") { 3 } else { 0 })
        );
        let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(json["summary"]["skipped"], 2);
        assert_eq!(json["summary"]["replace"], 1);
        assert_eq!(json["summary"]["create"], 2);
        assert_eq!(json["links"][0]["config"], "system.yaml");
        assert_eq!(json["links"][0]["scope"], "system");
        assert_eq!(json["links"][0]["action"], "create");
        assert_eq!(json["links"][1]["action"], "replace_file");
        assert!(json["links"][1]["backup_directory"]
            .as_str()
            .unwrap()
            .ends_with("backups"));
        assert_eq!(
            json["skipped"][0]["destinations"].as_array().unwrap().len(),
            2
        );
        assert_eq!(json["hostname"], current_test_hostname());
        assert!(output.stderr.is_empty());
    }
    assert_eq!(fs::read_to_string(root.join("user")).unwrap(), "old");
    assert!(!root.join("system").exists() && !root.join("backups").exists());
    assert_success(&run(&[]));
    let after = run(&["--check"]);
    assert_success(&after);
    assert!(String::from_utf8_lossy(&after.stdout).contains("up to date"));
    let after = run(&["--check", "--json"]);
    assert_success(&after);
    let json: serde_json::Value = serde_json::from_slice(&after.stdout).unwrap();
    assert_eq!(json["summary"]["unchanged"], 3);
    assert_eq!(json["links"][1]["action"], "unchanged");
}

#[test]
fn errors_outweigh_pending_changes_and_report_every_blocker() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    write_file(&root.join("source"), "source");
    write_file(&root.join("config.yaml"),
        "backup_directory: backups\nsymlinks:\n  source: target\n  missing-one: one\n  missing-two: two\n");
    let run = |args: &[&str]| {
        dot_conf_with_home(root)
            .current_dir(root)
            .args(args)
            .arg("config.yaml")
            .output()
            .unwrap()
    };
    let output = run(&["--check", "--json"]);
    assert_eq!(output.status.code(), Some(1));
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(json["summary"]["missing"], 2);
    assert_eq!(json["summary"]["create"], 1);
    assert_eq!(json["links"][0]["action"], "missing_source");
    assert!(!root.join("target").exists());
    let output = run(&[]);
    assert_failure(&output);
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(
        errors.contains("missing-one") && errors.contains("missing-two"),
        "{errors}"
    );
    assert!(!errors.contains("Caused by:"));
    assert!(!root.join("target").exists());
    write_file(&root.join("config.yaml"), "typo: backups\n");
    let output = run(&["--json"]);
    assert_eq!(output.status.code(), Some(1));
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(json["error"].as_str().unwrap().contains("unknown field"));
    assert!(output.stderr.is_empty());
}

#[test]
fn nested_non_directories_are_reported_alongside_other_blockers() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    write_file(&root.join("source"), "new");
    write_file(&root.join("blocked"), "old");
    write_file(&root.join("config.yaml"),
        "backup_directory: backups\nsymlinks:\n  source: [blocked/sub/folder/target, valid]\n  missing: other\n");
    let output = dot_conf_with_home(root)
        .current_dir(root)
        .args(["--json", "config.yaml"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(json["summary"]["blocked"], 1, "{json}");
    assert_eq!(json["summary"]["missing"], 1);
    assert_eq!(json["summary"]["create"], 1);
    assert_eq!(fs::read_to_string(root.join("blocked")).unwrap(), "old");
    assert!(!root.join("valid").exists());
}

#[cfg(unix)]
#[test]
fn controls_in_paths_are_escaped_in_text_but_exact_in_json() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    write_file(&root.join("source"), "new");
    write_file(
        &root.join("config.yaml"),
        "backup_directory: backups\nsymlinks:\n  source: \"target\\nFAKE\\e[31m\"\n",
    );
    let run = |args: &[&str]| {
        dot_conf_with_home(root)
            .current_dir(root)
            .args(args)
            .arg("config.yaml")
            .output()
            .unwrap()
    };
    let preview = run(&["--dry-run"]);
    assert_success(&preview);
    let text = String::from_utf8_lossy(&preview.stdout);
    assert!(text.contains(r"target\nFAKE\u{1b}[31m"), "{text}");
    let json: serde_json::Value = serde_json::from_slice(&run(&["--json"]).stdout).unwrap();
    assert!(json["links"][0]["destination"]
        .as_str()
        .unwrap()
        .ends_with("target\nFAKE\x1b[31m"));
    let apply = run(&["-v"]);
    assert_success(&apply);
    let messages = String::from_utf8_lossy(&apply.stderr);
    assert!(messages.contains(r"target\nFAKE\u{1b}[31m"), "{messages}");
}

#[test]
fn explicit_log_levels_override_module_filters() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    write_file(&root.join("source"), "new");
    write_file(
        &root.join("config.yaml"),
        "backup_directory: backups\nsymlinks:\n  source: target\n",
    );
    let silent = dot_conf_with_home(root)
        .current_dir(root)
        .env("RUST_LOG", "dot_conf=debug")
        .args(["-qq", "config.yaml"])
        .output()
        .unwrap();
    assert_success(&silent);
    assert!(silent.stderr.is_empty());
    let verbose = dot_conf_with_home(root)
        .current_dir(root)
        .env("RUST_LOG", "dot_conf=off")
        .args(["-v", "config.yaml"])
        .output()
        .unwrap();
    assert_success(&verbose);
    assert!(String::from_utf8_lossy(&verbose.stderr).contains("unchanged"));
}

#[test]
fn independent_config_errors_are_reported_in_one_pass() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    write_file(
        &root.join("a.yaml"),
        "backup_directory: backups\nunknown_option: true\n",
    );
    write_file(
        &root.join("b.yaml"),
        "backup_directory: backups\nsymlinks:\n  source: {hosts: [work], dest: target}\n",
    );
    let output = dot_conf_with_home(root)
        .current_dir(root)
        .args(["a.yaml", "b.yaml", "no-file.yaml"])
        .output()
        .unwrap();
    assert_failure(&output);
    let text = String::from_utf8_lossy(&output.stderr);
    for phrase in [
        "a.yaml",
        "unknown_option",
        "b.yaml",
        "destinations",
        "no-file.yaml",
        "--init",
    ] {
        assert!(text.contains(phrase), "missing {phrase} in {text}");
    }
    assert!(!root.join("backups").exists());
}

#[test]
fn init_and_preview_expand_the_same_home_path() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    let home = root.join("home");
    fs::create_dir(&home).unwrap();
    for option in ["--init", "--dry-run"] {
        let output = dot_conf_with_home(&home)
            .current_dir(root)
            .args([option, "~/my links.yaml"])
            .output()
            .unwrap();
        assert_success(&output);
    }
    assert!(home.join("my links.yaml").is_file());
    assert_eq!(fs::read_dir(home).unwrap().count(), 1);
    assert!(!root.join("~").exists());
}
