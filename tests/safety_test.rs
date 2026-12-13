pub mod common;

#[cfg(unix)]
use common::snapshot;
use common::{assert_success, Fixture};
use std::fs;

#[test]
fn self_mapping_is_rejected_by_preview_and_apply() {
    let f = Fixture::empty();
    f.write("source", "keep me");
    f.config("config.yaml", "backups", &[("source", "source")]);
    f.rejects_without_changes(&["config.yaml"], "source and destination are the same path");
}

#[test]
fn replacing_a_directory_cannot_move_its_source_or_backups() {
    for (source, backup) in [
        ("destination/source", "backups"),
        ("source", "destination/backups"),
    ] {
        let f = Fixture::empty();
        fs::create_dir(f.path("destination")).unwrap();
        f.write(source, "new");
        f.config("config.yaml", backup, &[(source, "destination")]);
        f.rejects_without_changes(&["config.yaml"], "would move or retarget");
    }
}

#[test]
fn destinations_cannot_overlap() {
    let f = Fixture::empty();
    f.write("source1", "one");
    f.write("source2", "two");
    f.config(
        "config.yaml",
        "backups",
        &[
            ("source1", "new-directory"),
            ("source2", "new-directory/child"),
        ],
    );
    f.rejects_without_changes(&["config.yaml"], "overlapping destinations");
}

#[test]
fn parent_components_cannot_hide_duplicate_destinations_across_configs() {
    let f = Fixture::empty();
    fs::create_dir(f.path("sub")).unwrap();
    f.write("source1", "one");
    f.write("source2", "two");
    f.config("a.yaml", "backups", &[("source1", "target")]);
    f.config("b.yaml", "backups", &[("source2", "sub/../target")]);
    f.rejects_without_changes(&["a.yaml", "b.yaml"], "configured more than once");
}

#[cfg(unix)]
#[test]
fn symlinked_parents_cannot_hide_duplicate_destinations() {
    let f = Fixture::empty();
    fs::create_dir(f.path("real")).unwrap();
    std::os::unix::fs::symlink(f.path("real"), f.path("alias")).unwrap();
    f.write("source1", "one");
    f.write("source2", "two");
    f.config(
        "config.yaml",
        "backups",
        &[("source1", "real/target"), ("source2", "alias/target")],
    );
    f.rejects_without_changes(&["config.yaml"], "configured more than once");
}

#[cfg(unix)]
#[test]
fn symlinks_cannot_hide_source_or_backup_containment() {
    for (source, backup, target) in [
        ("alias", "backups", "destination/source"),
        ("source", "alias", "destination/backups"),
    ] {
        let f = Fixture::empty();
        fs::create_dir_all(f.path("destination/backups")).unwrap();
        f.write("source", "new");
        f.write("destination/source", "keep");
        std::os::unix::fs::symlink(f.path(target), f.path("alias")).unwrap();
        f.config("config.yaml", backup, &[(source, "destination")]);
        f.rejects_without_changes(&["config.yaml"], "would move or retarget");
    }
}

#[test]
fn later_filesystem_blockers_are_found_before_any_config_changes() {
    let f = Fixture::empty();
    f.write("source", "new");
    f.write("target", "old");
    f.write("not-a-directory", "keep");
    f.config("a.yaml", "backups", &[("source", "target")]);
    f.write(
        "b.yaml",
        "backup_directory: backups\nsys_symlinks:\n  source: not-a-directory/target\n",
    );
    f.rejects_without_changes(&["a.yaml", "b.yaml"], "not-a-directory");
}

#[test]
fn later_missing_sources_fail_before_any_config_changes() {
    let f = Fixture::empty();
    f.write("source", "new");
    f.write("target", "old");
    f.config("a.yaml", "backups", &[("source", "target")]);
    f.config("b.yaml", "backups", &[("missing", "new-target")]);
    f.rejects_without_changes(&["a.yaml", "b.yaml"], "source missing");
}

#[test]
fn default_run_applies_both_scopes_quietly_without_sudo() {
    let f = Fixture::empty();
    f.write("source with spaces", "new");
    f.write("config.yaml", "backup_directory: backups\nsymlinks:\n  source with spaces: user\nsys_symlinks:\n  source with spaces: system\n");
    let output = f.run(&["config.yaml"]);
    assert_success(&output);
    assert!(output.stdout.is_empty());
    assert!(output.stderr.is_empty());
    for destination in ["user", "system"] {
        assert_eq!(fs::read_to_string(f.path(destination)).unwrap(), "new");
        assert!(f.path(destination).is_symlink());
    }
    assert!(!f.path("backups").exists());
    assert_success(&f.run(&["config.yaml"]));
    assert!(!f.path("backups").exists());
}

#[test]
fn empty_paths_destinations_and_host_names_fail() {
    for entry in [
        "source: []",
        "source: ''",
        "'': target",
        "source: {destinations: target, hosts: ['']}",
    ] {
        let f = Fixture::empty();
        f.write(
            "config.yaml",
            &format!("backup_directory: backups\nsymlinks:\n  {entry}\n"),
        );
        f.rejects_without_changes(
            &["config.yaml"],
            if entry.ends_with("[]") {
                "no destinations"
            } else if entry.contains("hosts:") {
                "empty hostname"
            } else {
                "path must not be empty"
            },
        );
    }
}

#[cfg(unix)]
#[test]
fn a_closed_output_pipe_returns_an_error_without_panicking_or_changing_files() {
    use std::os::fd::OwnedFd;
    use std::os::unix::net::UnixStream;
    use std::process::Stdio;
    let f = Fixture::empty();
    f.write("source", "new");
    f.config("config.yaml", "backups", &[("source", "target")]);
    let before = snapshot(f.root());
    let (writer, reader) = UnixStream::pair().unwrap();
    drop(reader);
    let output = f
        .command()
        .arg("--dry-run")
        .arg("config.yaml")
        .stdout(Stdio::from(OwnedFd::from(writer)))
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr).to_ascii_lowercase();
    assert!(stderr.contains("broken pipe"), "{stderr}");
    assert!(!stderr.contains("panicked"), "{stderr}");
    assert_eq!(snapshot(f.root()), before);
}

#[test]
fn a_directory_cannot_be_linked_inside_itself() {
    let f = Fixture::empty();
    fs::create_dir(f.path("source")).unwrap();
    f.config("config.yaml", "backups", &[("source", "source/recursive")]);
    f.rejects_without_changes(&["config.yaml"], "inside source directory");
}

#[cfg(windows)]
#[test]
fn windows_ambiguous_final_names_are_rejected() {
    for name in ["short~1", "trailing.", "trailing "] {
        let f = Fixture::empty();
        f.write("source", "new");
        f.config("config.yaml", "backups", &[("source", name)]);
        f.rejects_without_changes(&["config.yaml"], "Windows paths must use long filenames");
    }
}

#[test]
fn ambiguous_destinations_are_rejected_before_any_backup() {
    for destination in ["new/", "dir/", "dir/.", "dir/..", ".", "..", "   "] {
        let f = Fixture::empty();
        f.write("a", "first");
        f.write("b", "second");
        f.write("dir/keep", "old");
        f.write("target", "existing");
        f.write(
            "config.yaml",
            &format!("backup_directory: backups\nsymlinks:\n  a: target\n  b: '{destination}'\n"),
        );
        f.rejects_without_changes(&["config.yaml"], "destination");
    }
}

#[test]
fn configs_cannot_replace_a_loaded_file_or_its_parent() {
    for destination in ["config.yaml", "other/config.yaml", "other"] {
        let f = Fixture::empty();
        f.write("source", "new");
        f.write(
            "config.yaml",
            &format!("backup_directory: backups\nsymlinks:\n  source: {destination}\n"),
        );
        f.write("other/config.yaml", "backup_directory: backups\n");
        f.rejects_without_changes(&["config.yaml", "other/config.yaml"], "config file");
    }
}

#[cfg(unix)]
#[test]
fn protect_the_supplied_config_symlink_and_its_real_target() {
    for destination in ["alias", "actual/config.yaml", "actual"] {
        let f = Fixture::empty();
        f.write("source", "new");
        f.write(
            "actual/config.yaml",
            &format!("backup_directory: backups\nsymlinks:\n  source: {destination}\n"),
        );
        std::os::unix::fs::symlink("actual/config.yaml", f.path("alias")).unwrap();
        f.rejects_without_changes(&["alias"], "config file");
    }
}

#[test]
fn replacing_the_home_directory_is_rejected() {
    for destination in ["'~'", "home", "home/../home"] {
        let f = Fixture::empty();
        f.write("source", "new");
        f.write("home/keep", "existing");
        f.write(
            "config.yaml",
            &format!("backup_directory: backups\nsymlinks:\n  source: {destination}\n"),
        );
        f.rejects_without_changes(&["config.yaml"], "home directory");
    }
}

#[test]
fn invalid_link_options_identify_the_problem() {
    for (entry, issue) in [
        ("{destination: target, hostname: laptop}", "unknown field"),
        ("{host: laptop}", "missing field"),
        (
            "{destination: target, destinations: [extra]}",
            "duplicate field",
        ),
        ("{destination: target, hosts: []}", "empty host"),
        ("{destination: target, host: ' abc '}", "whitespace"),
        ("null", "destination"),
        ("[null]", "string"),
        ("{destination: target, host: null}", "string"),
        ("{destination: target, host: [null]}", "string"),
    ] {
        let f = Fixture::empty();
        f.write("source", "new");
        f.write(
            "config.yaml",
            &format!("backup_directory: backups\nsymlinks:\n  source: {entry}\n"),
        );
        f.rejects_without_changes(&["config.yaml"], issue);
        let output = f.run(&["config.yaml"]);
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(!error.contains("untagged enum"), "{error}");
    }
}

#[test]
fn equivalent_yaml_source_keys_cannot_silently_override_an_entry() {
    for alias in ["dir//source", "dir/./source", "dir/source/"] {
        let f = Fixture::empty();
        f.write("dir/source", "new");
        f.write(
            "config.yaml",
            &format!("backup_directory: backups\nsymlinks:\n  dir/source: one\n  {alias}: two\n"),
        );
        f.rejects_without_changes(&["config.yaml"], "configured more than once");
    }
}

#[test]
fn unsupported_tags_cannot_turn_into_literal_paths() {
    let f = Fixture::empty();
    f.write("source", "new");
    f.write("target", "original");
    for yaml in [
        "backup_directory: backups\nsymlinks:\n  source: !include target\n",
        "backup_directory: !env BACKUPS\nsymlinks:\n  source: target\n",
    ] {
        f.write("config.yaml", yaml);
        f.rejects_without_changes(&["config.yaml"], "failed parsing YAML");
    }
}

#[cfg(unix)]
#[test]
fn a_home_symlink_reached_through_an_alias_cannot_be_replaced() {
    let f = Fixture::empty();
    f.write("source", "new");
    f.write("actual/keep", "home");
    fs::create_dir(f.path("via")).unwrap();
    std::os::unix::fs::symlink("../actual", f.path("via/user")).unwrap();
    std::os::unix::fs::symlink("via/user", f.path("home")).unwrap();
    f.write(
        "config.yaml",
        "backup_directory: backups\nsymlinks:\n  source: via/user\n",
    );
    f.rejects_without_changes(&["config.yaml"], "home directory");
}

#[test]
fn booleans_are_not_backup_directory_names() {
    for value in ["false", "true", "null", "42"] {
        let f = Fixture::empty();
        f.write("source", "new");
        f.write("target", "old");
        f.write(
            "config.yaml",
            &format!("backup_directory: {value}\nsymlinks:\n  source: target\n"),
        );
        f.rejects_without_changes(&["config.yaml"], "backup_directory");
    }
}

#[test]
fn unquoted_scalars_cannot_select_sources_named_after_yaml_values() {
    for value in ["false", "true", "null", "42", "1.5"] {
        let f = Fixture::empty();
        f.write(value, "new");
        f.write("target", "old");
        for section in ["symlinks", "sys_symlinks"] {
            f.write(
                "config.yaml",
                &format!("backup_directory: backups\n{section}:\n  {value}: target\n"),
            );
            f.rejects_without_changes(&["config.yaml"], "a path string");
        }
    }
}
