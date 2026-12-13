pub mod common;

use common::{
    assert_failure, assert_success, current_test_hostname, non_matching_hostname, snapshot, Fixture,
};
use std::fs;

fn version(arg: &str) {
    let output = Fixture::empty().run(&[arg]);
    assert_success(&output);
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        format!("dot-conf {}\n", env!("CARGO_PKG_VERSION"))
    );
    assert!(output.stderr.is_empty());
}

#[test]
fn prints_version_with_long_flag() {
    version("--version");
}

#[test]
fn prints_version_with_short_flag() {
    version("-V");
}

fn vimrc() -> Fixture {
    let f = Fixture::empty();
    f.write("cfg/.vimrc", "new");
    f.config(
        "cfg/config.yaml",
        "~/.config/backup",
        &[(".vimrc", "~/.vimrc")],
    );
    f
}

#[test]
fn dry_run_reports_changes_without_mutating_files() {
    let f = vimrc();
    f.write("home/.vimrc", "old");
    let before = snapshot(f.root());
    let output = f.run(&["--dry-run", "cfg/config.yaml"]);
    assert_success(&output);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("Dry run: no files will be changed."));
    assert!(stdout.contains("[user] replace file"));
    assert!(stdout.contains("backup directory:"));
    assert_eq!(snapshot(f.root()), before);
}

fn skipped_system() -> Fixture {
    let f = vimrc();
    f.write("cfg/.sysrc", "sys");
    f.write(
        "cfg/config.yaml",
        &format!(
            "backup_directory: ~/.config/backup
symlinks:
  .vimrc: ~/.vimrc
sys_symlinks:
  .sysrc:
    destinations: system
    host: {}
",
            non_matching_hostname()
        ),
    );
    f
}

#[test]
fn dry_run_does_not_report_sudo_for_host_skipped_system_links() {
    let f = skipped_system();
    let output = f.run(&["--dry-run", "cfg/config.yaml"]);
    assert_success(&output);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(!stdout.contains("sudo"));
    assert!(stdout.contains("[user] create"));
    assert!(!stdout.contains("[system]"));
}

#[test]
fn all_scope_applies_user_links_without_sudo_when_system_links_are_host_skipped() {
    let f = skipped_system();
    assert_success(&f.run(&["cfg/config.yaml"]));
    assert!(f.path("home/.vimrc").is_symlink());
    assert!(!f.path("system").exists());
}

#[test]
fn missing_source_fails_with_actionable_error() {
    let f = Fixture::empty();
    f.config(
        "cfg/config.yaml",
        "~/.config/backup",
        &[(".missing", "~/.missing")],
    );
    let output = f.run(&["cfg/config.yaml"]);
    assert_failure(&output);
    assert!(String::from_utf8_lossy(&output.stderr).contains("source missing:"));
}

#[test]
fn invalid_later_config_does_not_apply_earlier_config() {
    let f = vimrc();
    f.write(
        "cfg/invalid.yaml",
        "backup_directory: ~/.config/backup\nbackup_dir: misspelled\n",
    );
    f.rejects_without_changes(&["cfg/config.yaml", "cfg/invalid.yaml"], "unknown field");
}

#[test]
fn dry_run_fails_when_create_destination_parent_is_invalid() {
    let f = vimrc();
    f.write("home/blocked", "not a directory");
    f.config(
        "cfg/config.yaml",
        "~/.config/backup",
        &[(".vimrc", "~/blocked/.vimrc")],
    );
    let output = f.run(&["-n", "cfg/config.yaml"]);
    assert_failure(&output);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("[user] blocked"));
    assert!(stdout.contains("destination parent"));
    assert!(!f.path("home/.config/backup").exists());
}

#[test]
fn dry_run_fails_when_backup_directory_is_invalid() {
    let f = vimrc();
    f.write("home/.vimrc", "old");
    f.write("home/blocked", "not a directory");
    f.config(
        "cfg/config.yaml",
        "~/blocked/backup",
        &[(".vimrc", "~/.vimrc")],
    );
    f.rejects_without_changes(&["cfg/config.yaml"], "blocked");
}

#[cfg(unix)]
#[test]
fn dry_run_accepts_symlinked_backup_directory() {
    let f = vimrc();
    f.write("home/.vimrc", "old");
    fs::create_dir_all(f.path("home/.config")).unwrap();
    fs::create_dir(f.path("home/real-backup")).unwrap();
    std::os::unix::fs::symlink("../real-backup", f.path("home/.config/backup")).unwrap();
    let before = snapshot(f.root());
    let output = f.run(&["-n", "cfg/config.yaml"]);
    assert_success(&output);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("[user] replace file"));
    assert!(!stdout.contains("[user] blocked"));
    assert_eq!(snapshot(f.root()), before);
}

#[cfg(unix)]
#[test]
fn dry_run_fails_when_backup_directory_lacks_search_permission() {
    use std::os::unix::fs::PermissionsExt;
    if rustix::process::geteuid().is_root() {
        return;
    }
    let f = vimrc();
    f.write("home/.vimrc", "old");
    let backup_dir = f.path("home/.config/backup");
    fs::create_dir_all(&backup_dir).unwrap();
    fs::set_permissions(&backup_dir, fs::Permissions::from_mode(0o200)).unwrap();
    let output = f.run(&["-n", "cfg/config.yaml"]);
    fs::set_permissions(&backup_dir, fs::Permissions::from_mode(0o700)).unwrap();

    assert_failure(&output);
    let diagnostic = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(diagnostic.contains("backup directory"), "{diagnostic}");
    assert_eq!(fs::read_to_string(f.path("home/.vimrc")).unwrap(), "old");
}

#[test]
fn no_arguments_teaches_the_preview_and_apply_workflow() {
    let output = Fixture::empty().run(&[]);
    assert_eq!(output.status.code(), Some(2));
    let help = String::from_utf8_lossy(&output.stderr);
    for example in ["--init", "dot-conf -n", "dot-conf -v", "--check"] {
        assert!(help.contains(example), "{help}");
    }
}

#[test]
fn init_creates_a_safe_config_once_and_conflicts_with_planning_options() {
    let f = Fixture::empty();
    let home = f.root();
    for option in [
        "--check",
        "--dry-run",
        "--json",
        "--user-only",
        "--sys-only",
    ] {
        let output = f.run(&["--init", option]);
        assert_eq!(output.status.code(), Some(2));
        assert!(!home.join("dot-conf.yaml").exists());
    }
    assert_success(&f.run(&["--init"]));
    let generated = fs::read_to_string(home.join("dot-conf.yaml")).unwrap();
    assert!(generated.contains("backup_directory:"));
    assert!(generated.contains("symlinks:"));
    assert_success(&f.run(&["-n", "dot-conf.yaml"]));
    assert_success(&f.run(&["dot-conf.yaml"]));
    assert_eq!(fs::read_dir(home).unwrap().count(), 1);
    f.write("dot-conf.yaml", "keep this");
    let output = f.run(&["--init"]);
    assert_failure(&output);
    assert!(String::from_utf8_lossy(&output.stderr).contains("dot-conf.yaml"));
    assert_eq!(
        fs::read_to_string(home.join("dot-conf.yaml")).unwrap(),
        "keep this"
    );
    let custom = f.run(&["--init", "my links.yaml"]);
    assert_success(&custom);
    assert!(String::from_utf8_lossy(&custom.stderr).contains("dot-conf --dry-run 'my links.yaml'"));
    assert!(home.join("my links.yaml").is_file());
}

#[cfg(unix)]
#[test]
fn init_wont_follow_an_existing_or_dangling_symlink() {
    let f = Fixture::empty();
    let home = f.root();
    for name in ["exists", "absent"] {
        let target = home.join(name);
        if name == "exists" {
            f.write(name, "preserve");
        }
        let alias = home.join(format!("{name}.yaml"));
        std::os::unix::fs::symlink(&target, &alias).unwrap();
        let output = f.command().arg("--init").arg(&alias).output().unwrap();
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
    let f = Fixture::empty();
    let root = f.root();
    let run = |args: &[&str]| {
        f.command()
            .args(args)
            .args(["user.yaml", "system.yaml"])
            .output()
            .unwrap()
    };
    f.write("source", "new");
    f.write("user", "old");
    f.write("user.yaml", &format!(
        "backup_directory: backups\nsymlinks:\n  source: [user, 'another file']\n  elsewhere: {{host: {}, destinations: [skip1, skip2]}}\n",
        non_matching_hostname()
    ));
    f.write(
        "system.yaml",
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
        assert_eq!(json["scope"], "all");
        assert_eq!(json["skipped"][0]["scope"], "user");
        assert_eq!(json["skipped"][0]["config"], "user.yaml");
        assert!(json["skipped"][0].get("config_index").is_none());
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
fn quiet_checks_and_apply_report_the_same_blockers_by_input() {
    let f = Fixture::empty();
    f.write(
        "system.yaml",
        "backup_directory: backups\nsys_symlinks:\n  missing-system: bin/tool\n",
    );
    f.config("user.yaml", "backups", &[("missing-user", ".vimrc")]);
    let before = snapshot(f.root());
    for args in [&["--check", "-q"][..], &[]] {
        let output = f
            .command()
            .args(args)
            .args(["user.yaml", "system.yaml"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1));
        assert!(output.stdout.is_empty());
        let stderr = String::from_utf8_lossy(&output.stderr);
        let issues: Vec<_> = stderr
            .lines()
            .filter(|line| line.contains("source missing"))
            .collect();
        assert_eq!(issues.len(), 2, "{stderr}");
        assert!(issues[0].contains("system.yaml") && issues[0].contains("missing-system"));
        assert!(issues[1].contains("user.yaml") && issues[1].contains("missing-user"));
    }
    let output = f.run(&[
        "--check",
        "--json",
        "--scope",
        "system",
        "user.yaml",
        "system.yaml",
    ]);
    assert_eq!(output.status.code(), Some(1));
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(json["scope"], "system");
    assert_eq!(json["summary"]["missing"], 1);
    assert_eq!(json["links"][0]["config"], "system.yaml");
    assert_eq!(snapshot(f.root()), before);
}

#[test]
fn one_missing_source_identifies_every_affected_link() {
    let f = Fixture::empty();
    f.write(
        "config.yaml",
        "backup_directory: backups\nsymlinks:\n  missing: [one, two]\n",
    );
    let before = snapshot(f.root());
    let preview = f.run(&["-n", "config.yaml"]);
    assert_failure(&preview);
    assert!(String::from_utf8_lossy(&preview.stdout).contains("2 links missing a source"));
    for args in [&["--check", "-q", "config.yaml"][..], &["config.yaml"]] {
        let out = f.run(args);
        assert_failure(&out);
        let errors = String::from_utf8_lossy(&out.stderr);
        let messages: Vec<_> = errors
            .lines()
            .filter(|line| line.contains("source missing"))
            .collect();
        assert_eq!(messages.len(), 2, "{errors}");
        assert!(
            messages[0].contains("one") && messages[1].contains("two"),
            "{errors}"
        );
    }
    assert_eq!(snapshot(f.root()), before);
}

#[test]
fn errors_outweigh_pending_changes_and_report_every_blocker() {
    let f = Fixture::empty();
    let root = f.root();
    f.write("source", "source");
    f.write("config.yaml",
        "backup_directory: backups\nsymlinks:\n  source: target\n  missing-one: one\n  missing-two: two\n");
    let run = |args: &[&str]| f.command().args(args).arg("config.yaml").output().unwrap();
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
    f.write("config.yaml", "typo: backups\n");
    let output = run(&["--json"]);
    assert_eq!(output.status.code(), Some(1));
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(json["error"].as_str().unwrap().contains("unknown field"));
    assert!(output.stderr.is_empty());
}

#[test]
fn nested_non_directories_are_reported_alongside_other_blockers() {
    let f = Fixture::empty();
    let root = f.root();
    f.write("source", "new");
    f.write("blocked", "old");
    f.write("config.yaml",
        "backup_directory: backups\nsymlinks:\n  source: [blocked/sub/folder/target, valid]\n  missing: other\n");
    let output = f.run(&["--json", "config.yaml"]);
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
fn unreadable_dependencies_do_not_hide_other_rows() {
    use std::os::unix::fs::symlink;

    let f = Fixture::empty();
    f.write("source", "new");
    f.write("target", "old");
    symlink("missing-folder", f.path("broken")).unwrap();
    symlink("loop", f.path("loop")).unwrap();
    f.write(
        "links.yaml",
        "backup_directory: backups\nsymlinks:\n  source: [broken/one, loop/two, absent/../five, valid]\n  missing: three\n  loop/file: four\n",
    );
    f.config("replace.yaml", "broken/saved", &[("source", "target")]);
    let before = snapshot(f.root());
    let output = f.run(&["--check", "--json", "links.yaml", "replace.yaml"]);
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(output.status.code(), Some(1), "{json}");
    assert_eq!(json["summary"]["blocked"], 5, "{json}");
    assert_eq!(json["summary"]["missing"], 1);
    assert_eq!(json["summary"]["create"], 1);
    assert_eq!(snapshot(f.root()), before);
    f.rejects_without_changes(&["links.yaml", "replace.yaml"], "source missing");
}

#[cfg(unix)]
#[test]
fn controls_in_paths_are_escaped_in_text_but_exact_in_json() {
    let f = Fixture::empty();
    f.write("source", "new");
    f.write(
        "config.yaml",
        "backup_directory: backups\nsymlinks:\n  source: \"target\\nFAKE\\e[31m\"\n",
    );
    let run = |args: &[&str]| f.command().args(args).arg("config.yaml").output().unwrap();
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
    let f = Fixture::empty();
    f.write("source", "new");
    f.write(
        "config.yaml",
        "backup_directory: backups\nsymlinks:\n  source: target\n",
    );
    let silent = f
        .command()
        .env("RUST_LOG", "dot_conf=debug")
        .args(["-qq", "config.yaml"])
        .output()
        .unwrap();
    assert_success(&silent);
    assert!(silent.stderr.is_empty());
    let verbose = f
        .command()
        .env("RUST_LOG", "dot_conf=off")
        .args(["-v", "config.yaml"])
        .output()
        .unwrap();
    assert_success(&verbose);
    assert!(String::from_utf8_lossy(&verbose.stderr).contains("unchanged"));
}

#[test]
fn independent_config_errors_are_reported_in_one_pass() {
    let f = Fixture::empty();
    let root = f.root();
    f.write(
        "a.yaml",
        "backup_directory: backups\nunknown_option: true\n",
    );
    f.write(
        "b.yaml",
        "backup_directory: backups\nsymlinks:\n  source: {hosts: [work], dest: target}\n",
    );
    let output = f.run(&["a.yaml", "b.yaml", "no-file.yaml"]);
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
    let f = Fixture::empty();
    let root = f.root();
    let home = root.join("home");
    fs::create_dir(&home).unwrap();
    for option in ["--init", "--dry-run"] {
        let output = f.run(&[option, "~/my links.yaml"]);
        assert_success(&output);
    }
    assert!(home.join("my links.yaml").is_file());
    assert_eq!(fs::read_dir(home).unwrap().count(), 1);
    assert!(!root.join("~").exists());
}
