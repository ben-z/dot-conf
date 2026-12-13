pub mod common;

use common::{current_test_hostname, non_matching_hostname, snapshot, Fixture};
use dot_conf::{DotConf, LinkPreviewState, Scope};
use std::fs;
use std::path::{Path, PathBuf};

fn config(f: &Fixture, sections: &str) -> DotConf {
    DotConf::from_yaml_str(
        &format!("backup_directory: backups\n{sections}\n"),
        f.root(),
        &f.path("home"),
    )
    .unwrap()
}

fn only_backup(f: &Fixture) -> PathBuf {
    let backups = f.entries("backups");
    assert_eq!(backups.len(), 1);
    backups.into_iter().next().unwrap()
}

#[cfg(unix)]
use std::os::unix::fs::symlink as file_link;
#[cfg(windows)]
use std::os::windows::fs::symlink_file as file_link;

#[test]
fn library_validation_checks_cross_file_conflicts_in_the_selected_scope() {
    let f = Fixture::empty();
    f.write("a", "one");
    f.write("b", "two");
    let first = config(&f, "symlinks:\n  a: target");
    let second = config(&f, "sys_symlinks:\n  b: target");
    let configs = [&first, &second];
    let before = snapshot(f.root());
    DotConf::validate_configs(&configs, Scope::User).unwrap();
    DotConf::validate_configs(&configs, Scope::Sys).unwrap();
    assert!(DotConf::validate_configs(&configs, Scope::All).is_err());
    assert!(DotConf::plan(&configs, Scope::All).is_err());
    assert!(DotConf::apply_configs(&configs, Scope::All).is_err());
    assert_eq!(snapshot(f.root()), before);
}

#[test]
fn applying_configs_rechecks_the_filesystem_after_a_valid_plan() {
    let f = Fixture::empty();
    f.write("user", "new");
    f.write("system", "new");
    f.write("home/first", "old");
    let user = config(&f, "symlinks:\n  user: second");
    let system = config(&f, "sys_symlinks:\n  system: first");
    let configs = [&user, &system];
    let plan = DotConf::plan(&configs, Scope::All).unwrap();
    assert!(plan.blockers().next().is_none());
    assert!(plan.hostname.is_none());
    assert_eq!(plan.links[0].config_index, 1);
    assert_eq!(plan.links[1].config_index, 0);

    fs::rename(f.path("user"), f.path("moved")).unwrap();
    let before = snapshot(f.root());
    let next = DotConf::plan(&configs, Scope::All).unwrap();
    let mut blockers = next.blockers();
    assert_eq!(blockers.next().unwrap().0, 0);
    assert!(blockers.next().is_none());
    assert!(DotConf::apply_configs(&configs, Scope::All).is_err());
    assert_eq!(snapshot(f.root()), before);
}

#[test]
fn loads_and_applies_basic_config() {
    let f = Fixture::empty();
    let vim = f.write("repo/.vimrc", "set nu");
    f.write("repo/.bashrc", "alias ll='ls -al'");
    let yaml = f.write(
        "repo/config.yaml",
        &format!(
            "backup_directory: backups\nsymlinks:\n  .vimrc: '{}'\n  .bashrc: '{}'\n",
            f.path("home/.vimrc").display(),
            f.path("home/.bashrc").display()
        ),
    );
    DotConf::from_yaml_file(yaml)
        .unwrap()
        .apply(Scope::User)
        .unwrap();
    assert!(f.path("home/.vimrc").is_symlink());
    assert_eq!(
        f.path("home/.vimrc").canonicalize().unwrap(),
        vim.canonicalize().unwrap()
    );
    assert!(f.path("home/.bashrc").is_symlink());
    assert!(!f.path("repo/backups").exists());
}

#[test]
fn supports_multiple_destinations() {
    let f = Fixture::empty();
    f.write(".tmux.conf", "set -g mouse on");
    let conf = config(
        &f,
        "symlinks:\n  .tmux.conf:\n    - .tmux.conf\n    - .config/tmux/tmux.conf",
    );
    conf.apply(Scope::User).unwrap();
    assert!(f.path("home/.tmux.conf").is_symlink());
    assert!(f.path("home/.config/tmux/tmux.conf").is_symlink());
}

#[test]
fn creates_backup_for_existing_files() {
    let f = Fixture::empty();
    f.write(".vimrc", "new");
    f.write("home/.vimrc", "old");
    config(&f, "symlinks:\n  .vimrc: .vimrc")
        .apply(Scope::User)
        .unwrap();
    let backup = only_backup(&f);
    assert_eq!(fs::read_to_string(&backup).unwrap(), "old");
    let name = backup.file_name().unwrap().to_string_lossy();
    assert!(name.starts_with(".vimrc.") && name.ends_with(".bak"));
    assert!(name.contains('T') && name.contains("Z.") && !name.contains(':'));
}

#[test]
fn reapplying_existing_link_is_noop() {
    let f = Fixture::empty();
    let source = f.write(".vimrc", "new");
    let conf = config(&f, "symlinks:\n  .vimrc: .vimrc");
    conf.apply(Scope::User).unwrap();
    let before = snapshot(f.root());
    let previews = conf.preview(Scope::User).unwrap();
    assert_eq!(previews.len(), 1);
    assert_eq!(previews[0].state, LinkPreviewState::Unchanged);
    conf.apply(Scope::User).unwrap();
    assert_eq!(snapshot(f.root()), before);
    assert!(f.path("home/.vimrc").is_symlink());
    assert_eq!(
        f.path("home/.vimrc").canonicalize().unwrap(),
        source.canonicalize().unwrap()
    );
    assert!(!f.path("backups").exists());
}

#[test]
fn creates_backup_for_existing_directories() {
    let f = Fixture::empty();
    f.write("nvim/init.lua", "new");
    f.write("home/.config/nvim/init.lua", "old");
    config(&f, "symlinks:\n  nvim: .config/nvim")
        .apply(Scope::User)
        .unwrap();
    let backup = only_backup(&f);
    assert!(backup.is_dir());
    assert_eq!(fs::read_to_string(backup.join("init.lua")).unwrap(), "old");
    assert!(f.path("home/.config/nvim").is_symlink());
    assert_eq!(
        f.path("home/.config/nvim").canonicalize().unwrap(),
        f.path("nvim").canonicalize().unwrap()
    );
}

#[test]
fn rejects_source_destination_self_mapping() {
    let f = Fixture::empty();
    f.write("home/.vimrc", "set nu");
    let before = snapshot(f.root());
    let err = config(&f, "symlinks:\n  home/.vimrc: .vimrc")
        .apply(Scope::User)
        .unwrap_err();
    assert!(format!("{err:#}").contains("source and destination are the same path"));
    assert_eq!(snapshot(f.root()), before);
}

#[test]
fn applies_matching_host_links_only() {
    let f = Fixture::empty();
    for name in ["always", "work", "personal"] {
        f.write(name, name);
    }
    let hostname = current_test_hostname();
    let matching = hostname.split('.').next().unwrap();
    let other = non_matching_hostname();
    let conf = config(
        &f,
        &format!(
            "symlinks:
  always: always
  work:
    destinations: work
    host: '{matching}'
  personal:
    destinations: [personal]
    hosts: [{other}]"
        ),
    );
    conf.apply(Scope::User).unwrap();
    assert!(f.path("home/always").is_symlink());
    assert!(f.path("home/work").is_symlink());
    assert!(!f.path("home/personal").exists());
}

#[test]
fn backs_up_relative_symlink_targets_as_resolved_links() {
    let f = Fixture::empty();
    f.write(".vimrc", "new");
    let target = f.write("home/targets/.vimrc", "old");
    fs::create_dir(f.path("home/links")).unwrap();
    file_link("../targets/.vimrc", f.path("home/links/.vimrc")).unwrap();
    config(&f, "symlinks:\n  .vimrc: links/.vimrc")
        .apply(Scope::User)
        .unwrap();
    let backup = only_backup(&f);
    assert!(backup.is_symlink());
    assert_eq!(
        backup.canonicalize().unwrap(),
        target.canonicalize().unwrap()
    );
}

#[test]
fn creates_distinct_backups_for_matching_destination_names() {
    let f = Fixture::empty();
    f.write("first", "new-a");
    f.write("second", "new-b");
    f.write("home/one/config", "old-a");
    f.write("home/two/config", "old-b");
    config(&f, "symlinks:\n  first: one/config\n  second: two/config")
        .apply(Scope::User)
        .unwrap();
    let mut saved: Vec<_> = f
        .entries("backups")
        .into_iter()
        .map(|p| fs::read_to_string(p).unwrap())
        .collect();
    saved.sort();
    assert_eq!(saved, ["old-a", "old-b"]);
}

fn parse_error(yaml: &str) -> String {
    let err = DotConf::from_yaml_str(yaml, Path::new("."), Path::new(".")).unwrap_err();
    format!("{err:#}")
}

#[test]
fn rejects_duplicate_source_keys() {
    let err = parse_error("backup_directory: backup\nsymlinks:\n  .vimrc: one\n  .vimrc: two\n");
    assert!(err.contains("duplicate mapping key"), "{err}");
}

#[test]
fn rejects_duplicate_destinations() {
    let err = parse_error(
        "backup_directory: backup\nsymlinks:\n  vimrc: .profile\n  profile: .profile\n",
    );
    assert!(err.contains("configured more than once"), "{err}");
}

#[test]
fn rejects_unknown_config_keys() {
    let err = parse_error("backup_directory: backup\nbackup_dir: misspelled\n");
    assert!(err.contains("unknown field"), "{err}");
}

#[test]
fn rejects_user_home_tilde_forms() {
    assert!(parse_error("backup_directory: ~other/backup\n").contains("unsupported home path"));
}

#[test]
fn resolves_relative_backup_directory_against_config_dir() {
    let f = Fixture::empty();
    f.write("cfg/.vimrc", "new");
    let target = f.write("home/.vimrc", "old");
    let yaml = f.write(
        "cfg/config.yaml",
        &format!(
            "backup_directory: backups\nsymlinks:\n  .vimrc: '{}'\n",
            target.display()
        ),
    );
    DotConf::from_yaml_file(yaml)
        .unwrap()
        .apply(Scope::User)
        .unwrap();
    let mut saved = fs::read_dir(f.path("cfg/backups")).unwrap();
    assert_eq!(
        fs::read_to_string(saved.next().unwrap().unwrap().path()).unwrap(),
        "old"
    );
    assert!(saved.next().is_none());
    assert!(!f.path("backups").exists());
}

#[test]
fn resolves_sources_against_canonical_config_path() {
    let f = Fixture::empty();
    let real = f.write("real/.vimrc", "real");
    f.write("alias/.vimrc", "other");
    let dest = f.path("home/.vimrc");
    let yaml = f.write(
        "real/config.yaml",
        &format!(
            "backup_directory: backups\nsymlinks:\n  .vimrc: '{}'\n",
            dest.display()
        ),
    );
    let linked = f.path("alias/config.yaml");
    file_link(yaml, &linked).unwrap();
    DotConf::from_yaml_file(linked)
        .unwrap()
        .apply(Scope::User)
        .unwrap();
    assert_eq!(dest.canonicalize().unwrap(), real.canonicalize().unwrap());
}

#[test]
fn backs_up_dangling_symlink_destinations() {
    let f = Fixture::empty();
    f.write(".vimrc", "new");
    fs::create_dir(f.path("home")).unwrap();
    let missing = f.path("home/missing-vimrc");
    file_link(&missing, f.path("home/.vimrc")).unwrap();
    config(&f, "symlinks:\n  .vimrc: .vimrc")
        .apply(Scope::User)
        .unwrap();
    let backup = only_backup(&f);
    assert!(backup.is_symlink());
    assert_eq!(fs::read_link(backup).unwrap(), missing);
}

#[test]
fn all_scope_does_not_apply_user_links_after_system_link_failure() {
    let f = Fixture::empty();
    f.write(".vimrc", "user");
    f.write(".sysrc", "sys");
    f.write("home/blocked", "not a directory");
    let before = snapshot(f.root());
    let conf = config(
        &f,
        "symlinks:\n  .vimrc: .vimrc\nsys_symlinks:\n  .sysrc: blocked/sysrc",
    );
    let err = conf.apply(Scope::All).unwrap_err();
    assert!(format!("{err:#}").contains("sysrc"));
    assert_eq!(snapshot(f.root()), before);
}

#[test]
fn rejects_nonexistent_sources() {
    let f = Fixture::empty();
    let err = config(&f, "symlinks:\n  .missing: .missing")
        .apply(Scope::User)
        .unwrap_err();
    assert!(format!("{err:#}").contains("source missing:"));
    assert!(!f.path("home/.missing").exists());
}

#[test]
fn applies_system_scope_only() {
    let f = Fixture::empty();
    f.write(".sysrc", "sys");
    config(
        &f,
        "sys_symlinks:\n  .sysrc: etc/sysrc\nsymlinks:\n  missing: ignored",
    )
    .apply(Scope::Sys)
    .unwrap();
    assert!(f.path("home/etc/sysrc").is_symlink());
    assert!(!f.path("home/ignored").exists());
    assert!(!f.path("backups").exists());
}

#[test]
fn relative_library_bases_produce_absolute_targets_in_nested_directories() {
    let tmp = tempfile::tempdir_in(".").unwrap();
    let base = Path::new(tmp.path().file_name().unwrap());
    fs::create_dir(base.join("repo")).unwrap();
    fs::write(base.join("repo/source"), "new").unwrap();
    let cfg = DotConf::from_yaml_str(
        "backup_directory: saved\nsymlinks:\n  source: nested/target\n",
        &base.join("repo"),
        &base.join("destination"),
    )
    .unwrap();
    let plan = cfg.preview(Scope::All).unwrap();
    assert!(plan[0].source.is_absolute() && plan[0].destination.is_absolute());
    cfg.apply(Scope::All).unwrap();
    let dest = base.join("destination/nested/target");
    assert_eq!(fs::read_to_string(dest).unwrap(), "new");
    assert_eq!(
        cfg.preview(Scope::All).unwrap()[0].state,
        LinkPreviewState::Unchanged
    );
}

#[test]
fn quoted_scalar_names_remain_valid_paths() {
    let f = Fixture::empty();
    f.write("true", "new");
    f.write("42", "old");
    let cfg = DotConf::from_yaml_str(
        "backup_directory: 'false'\nsymlinks:\n  'true': '42'\n",
        f.root(),
        f.root(),
    )
    .unwrap();
    cfg.apply(Scope::All).unwrap();
    assert_eq!(fs::read_to_string(f.path("42")).unwrap(), "new");
    let backup = fs::read_dir(f.path("false"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    assert_eq!(fs::read_to_string(backup).unwrap(), "old");
}

#[cfg(windows)]
#[test]
fn a_dangling_directory_symlink_stays_a_directory_link_in_the_backup() {
    use std::os::windows::fs::{symlink_dir, FileTypeExt};
    let f = Fixture::empty();
    f.write("source", "file");
    fs::create_dir(f.path("home")).unwrap();
    symlink_dir("missing", f.path("home/link")).unwrap();
    config(&f, "symlinks:\n  source: link")
        .apply(Scope::User)
        .unwrap();
    let backup = only_backup(&f);
    assert!(backup
        .symlink_metadata()
        .unwrap()
        .file_type()
        .is_symlink_dir());
    assert_eq!(fs::read_link(backup).unwrap(), f.path("home/missing"));
    assert!(f
        .path("home/link")
        .symlink_metadata()
        .unwrap()
        .file_type()
        .is_symlink_file());
}
