pub mod common;

use common::Fixture;
#[cfg(unix)]
use std::fs;

#[cfg(any(target_os = "macos", windows))]
const PATH_ALIASES: [(&str, &str); 5] = [
    ("source", "SOURCE"),
    ("café", "cafe\u{301}"),
    ("S", "ſ"),
    ("Σ", "ς"),
    ("ß", "ss"),
];

#[cfg(any(target_os = "macos", windows))]
#[test]
fn case_and_unicode_aliases_cannot_replace_their_source() {
    for (source, destination) in PATH_ALIASES {
        let f = Fixture::empty();
        f.write(source, "preserve source");
        f.config("config.yaml", "backups", &[(source, destination)]);
        f.rejects_without_changes(&["config.yaml"], "source and destination are the same path");
    }
}

#[cfg(any(target_os = "macos", windows))]
#[test]
fn absent_case_and_unicode_destination_aliases_are_rejected_across_configs() {
    for (first, second) in PATH_ALIASES {
        let f = Fixture::empty();
        f.write("input1", "one");
        f.write("input2", "two");
        f.config("a.yaml", "backups", &[("input1", first)]);
        f.config("b.yaml", "backups", &[("input2", second)]);
        f.rejects_without_changes(&["a.yaml", "b.yaml"], "configured more than once");
    }
}

#[cfg(unix)]
#[test]
fn replacing_a_symlink_parent_cannot_retarget_another_source() {
    let f = Fixture::empty();
    f.write("old/config", "old source");
    f.write("a-new/config", "new source");
    std::os::unix::fs::symlink("old", f.path("alias")).unwrap();
    f.config(
        "config.yaml",
        "backups",
        &[("a-new", "alias"), ("alias/config", "target")],
    );
    f.rejects_without_changes(&["config.yaml"], "would move or retarget source");
}

#[cfg(unix)]
#[test]
fn replacing_a_symlink_parent_cannot_retarget_the_backup_directory() {
    let f = Fixture::empty();
    f.write("old/keep", "preserve old directory");
    f.write("a-new/keep", "preserve new directory");
    f.write("source", "new file");
    f.write("target", "old file");
    std::os::unix::fs::symlink("old", f.path("alias")).unwrap();
    f.config(
        "config.yaml",
        "alias/saved",
        &[("a-new", "alias"), ("source", "target")],
    );
    f.rejects_without_changes(&["config.yaml"], "would move or retarget backup directory");
}

#[cfg(unix)]
#[test]
fn replacing_a_link_in_a_source_symlink_chain_is_rejected() {
    let f = Fixture::empty();
    f.write("old-source", "preserve original source");
    f.write("a-new-source", "new source");
    std::os::unix::fs::symlink("middle", f.path("source-alias")).unwrap();
    std::os::unix::fs::symlink("old-source", f.path("middle")).unwrap();
    f.config(
        "config.yaml",
        "backups",
        &[("a-new-source", "middle"), ("source-alias", "target")],
    );
    f.rejects_without_changes(&["config.yaml"], "would move or retarget source");
}

#[cfg(unix)]
#[test]
fn replacing_a_link_in_a_backup_symlink_chain_is_rejected() {
    let f = Fixture::empty();
    f.write("old/keep", "preserve old directory");
    f.write("a-new/keep", "preserve new directory");
    f.write("source", "new file");
    f.write("target", "old file");
    std::os::unix::fs::symlink("middle", f.path("backup-alias")).unwrap();
    std::os::unix::fs::symlink("old", f.path("middle")).unwrap();
    f.config(
        "config.yaml",
        "backup-alias",
        &[("a-new", "middle"), ("source", "target")],
    );
    f.rejects_without_changes(&["config.yaml"], "would move or retarget backup directory");
}

#[cfg(unix)]
#[test]
fn parent_components_in_a_symlink_cycle_do_not_evade_cycle_detection() {
    let f = Fixture::empty();
    fs::create_dir(f.path("sub")).unwrap();
    std::os::unix::fs::symlink("sub/../source", f.path("source")).unwrap();
    f.config("config.yaml", "backups", &[("source", "target")]);
    f.rejects_without_changes(&["config.yaml"], "failed inspecting source");
}

#[test]
fn explicit_null_host_filters_are_rejected() {
    for field in ["host", "hosts"] {
        for null in ["null", "~", ""] {
            let f = Fixture::empty();
            f.write("source", "new file");
            f.write(
                "config.yaml",
                &format!(
                    "backup_directory: backups\nsymlinks:\n  source:\n    destinations: target\n    {field}: {null}\n"
                ),
            );
            f.rejects_without_changes(&["config.yaml"], "failed parsing YAML");
        }
    }
}

#[cfg(unix)]
#[test]
fn replacing_a_target_cannot_break_a_link_reported_as_unchanged() {
    let f = Fixture::empty();
    f.write("old", "existing");
    f.write("new", "replacement");
    std::os::unix::fs::symlink("old", f.path("middle")).unwrap();
    std::os::unix::fs::symlink("middle", f.path("alias")).unwrap();
    f.config("a.yaml", "backups", &[("old", "alias")]);
    f.config("b.yaml", "backups", &[("new", "middle")]);
    f.rejects_without_changes(&["a.yaml", "b.yaml"], "unchanged link");
}

#[test]
fn directory_cycles_across_scopes_and_configs_are_rejected() {
    let f = Fixture::empty();
    for name in ["one", "two", "three"] {
        f.write(&format!("{name}/keep"), "original");
    }
    f.config(
        "a.yaml",
        "backups",
        &[("one", "two/nested/first"), ("two", "three/second")],
    );
    f.write(
        "b.yaml",
        "backup_directory: backups\nsys_symlinks:\n  three: one/third\n",
    );
    f.rejects_without_changes(&["a.yaml", "b.yaml"], "directory cycle");
}

#[cfg(unix)]
#[test]
fn trailing_separators_cannot_hide_an_alias_that_the_plan_replaces() {
    use std::os::unix::fs::symlink;

    for alias in ["alias/", "alias//", "alias/./"] {
        for role in ["source", "backup directory", "unchanged link"] {
            let f = Fixture::empty();
            f.write("old/keep", "old");
            f.write("new/keep", "new");
            f.write("destination", "original");
            symlink("old", f.path("alias")).unwrap();
            symlink(alias, f.path("correct")).unwrap();
            f.config("one.yaml", "backups", &[("new", "alias")]);
            match role {
                "source" => f.config("two.yaml", "backups", &[(alias, "destination")]),
                "backup directory" => f.config("two.yaml", alias, &[("new/keep", "destination")]),
                _ => f.config("two.yaml", "backups", &[("old", "correct")]),
            }
            f.rejects_without_changes(&["one.yaml", "two.yaml"], role);
        }
    }
}

#[cfg(unix)]
#[test]
fn trailing_separator_on_home_cannot_hide_a_symlink() {
    let f = Fixture::empty();
    f.write("old/keep", "old");
    f.write("new/keep", "new");
    std::os::unix::fs::symlink("old", f.path("home")).unwrap();
    f.config("config.yaml", "backups", &[("new", "home")]);
    let before = common::snapshot(f.root());
    for args in [&["-n", "config.yaml"][..], &["config.yaml"]] {
        let out = f
            .command()
            .env("HOME", f.path("home/"))
            .args(args)
            .output()
            .unwrap();
        common::assert_failure(&out);
        assert!(String::from_utf8_lossy(&out.stderr).contains("home directory"));
        assert_eq!(common::snapshot(f.root()), before);
    }
}
