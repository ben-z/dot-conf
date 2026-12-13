pub mod common;

use common::{assert_success, Fixture};
use std::fs;
use std::path::PathBuf;
#[cfg(unix)]
#[test]
fn workstation_bootstrap_is_previewable_repeatable_and_preserves_replaced_state() {
    let f = Fixture::empty();
    let root = f.root();
    let home = root.join("home");
    let dotfiles = root.join("dotfiles");
    let system = root.join("system");

    f.write("dotfiles/.vimrc", "set number\n");
    f.write("dotfiles/.tmux.conf", "set -g mouse on\n");
    f.write("dotfiles/nvim/init.lua", "vim.o.number = true\n");
    f.write("dotfiles/sysctl.conf", "kern.test=1\n");

    f.write("home/.vimrc", "old vimrc\n");
    f.write("home/.config/nvim/init.lua", "old nvim\n");
    let old_tmux_target = home.join("old-tmux.conf");
    f.write("home/old-tmux.conf", "old tmux\n");
    std::os::unix::fs::symlink(&old_tmux_target, home.join(".tmux.conf")).unwrap();

    let name = "dotfiles/dot-conf.yaml";
    f.write(
        name,
        "backup_directory: ~/.config/backup
symlinks:
  .vimrc: ~/.vimrc
  .tmux.conf:
    - ~/.tmux.conf
    - ~/.config/tmux/tmux.conf
  nvim: ~/.config/nvim
sys_symlinks:
  sysctl.conf: system/sysctl.conf
",
    );
    let dry_run = f.run(&["--dry-run", name]);
    assert_success(&dry_run);
    let stdout = String::from_utf8_lossy(&dry_run.stdout);
    assert!(stdout.contains("[user] replace file"));
    assert!(stdout.contains("[user] replace symlink"));
    assert!(stdout.contains("[user] replace directory"));
    assert!(stdout.contains("[system] create"));
    assert!(!home.join(".config/backup").exists());

    assert_success(&f.run(&["--scope", "user", name]));
    for (destination, source) in [
        (".vimrc", ".vimrc"),
        (".tmux.conf", ".tmux.conf"),
        (".config/tmux/tmux.conf", ".tmux.conf"),
        (".config/nvim", "nvim"),
    ] {
        assert!(home.join(destination).is_symlink());
        assert_eq!(
            home.join(destination).canonicalize().unwrap(),
            dotfiles.join(source).canonicalize().unwrap()
        );
    }
    assert!(!system.join("sysctl.conf").exists());

    let backups = f.entries("home/.config/backup");
    assert_eq!(backups.len(), 3);
    for prefix in [".vimrc.", ".tmux.conf.", "nvim."] {
        assert!(backups.iter().any(|path| path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with(prefix)));
    }
    assert!(backups
        .iter()
        .any(|path| path.is_dir()
            && fs::read_to_string(path.join("init.lua")).unwrap() == "old nvim\n"));
    assert!(backups.iter().any(|path| path.is_symlink()
        && path.canonicalize().unwrap() == old_tmux_target.canonicalize().unwrap()));
    assert!(backups
        .iter()
        .any(|path| path.is_file() && fs::read_to_string(path).unwrap() == "old vimrc\n"));

    let applied = common::snapshot(f.root());
    assert_success(&f.run(&["--scope", "user", name]));
    assert_eq!(common::snapshot(f.root()), applied);
    let second_dry_run = f.run(&["--dry-run", "--scope", "user", name]);
    assert_success(&second_dry_run);
    let stdout = String::from_utf8_lossy(&second_dry_run.stdout);
    assert_eq!(stdout.matches("[user] unchanged").count(), 4);
    assert!(!stdout.contains("replace"));
}

#[test]
fn multiple_config_files_are_validated_before_any_link_is_applied() {
    let f = Fixture::empty();
    f.write("dotfiles/.vimrc", "set number\n");
    f.write("dotfiles/.gitconfig", "[user]\n  name = Test\n");
    f.config(
        "dotfiles/shell.yaml",
        "~/.config/backup",
        &[(".vimrc", "~/.vimrc")],
    );
    f.config(
        "dotfiles/git.yaml",
        "~/.config/backup",
        &[(".gitconfig", "~/.vimrc")],
    );
    f.rejects_without_changes(
        &["dotfiles/shell.yaml", "dotfiles/git.yaml"],
        "configured more than once",
    );
}

#[test]
fn long_destination_names_are_backed_up_and_reported() {
    let f = Fixture::empty();
    let root = f.root();
    let name = format!("long-{}", "n".repeat(210));
    f.write("source", "new");
    f.write(&name, "old");
    f.write(
        "config.yaml",
        &format!("backup_directory: backups\nsymlinks:\n  source: {name}\n"),
    );
    let output = f.run(&["-v", "config.yaml"]);
    assert_success(&output);
    let [backup]: [PathBuf; 1] = f.entries("backups").try_into().unwrap();
    assert_eq!(fs::read_to_string(&backup).unwrap(), "old");
    assert_eq!(fs::read_to_string(root.join(&name)).unwrap(), "new");
    assert!(String::from_utf8_lossy(&output.stderr)
        .contains(backup.file_name().unwrap().to_str().unwrap()));
    assert!(output.stdout.is_empty());
}

#[cfg(unix)]
#[test]
fn new_backup_directories_are_private_and_existing_permissions_are_respected() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::empty();
    let root = f.root();
    fs::create_dir(root.join("existing")).unwrap();
    fs::set_permissions(root.join("existing"), fs::Permissions::from_mode(0o750)).unwrap();
    f.write("source", "new");
    f.write("target", "old");
    f.write(
        "config.yaml",
        "backup_directory: existing/backups\nsymlinks:\n  source: target\n",
    );
    let output = f.run(&["config.yaml"]);
    assert_success(&output);
    for (path, mode) in [("existing", 0o750), ("existing/backups", 0o700)] {
        assert_eq!(
            fs::metadata(root.join(path)).unwrap().permissions().mode() & 0o777,
            mode
        );
    }
}
