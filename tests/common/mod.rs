//! Isolated filesystem and CLI helpers shared by the integration suites.
//! Only subprocesses get a temporary HOME. Library tests use explicit bases.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::{tempdir, TempDir};

pub struct Fixture(TempDir);

impl Fixture {
    pub fn empty() -> Self {
        Self(tempdir().unwrap())
    }

    pub fn root(&self) -> &Path {
        self.0.path()
    }

    pub fn path(&self, name: &str) -> PathBuf {
        self.root().join(name)
    }

    pub fn write(&self, name: &str, contents: &str) -> PathBuf {
        let path = self.path(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, contents).unwrap();
        path
    }

    pub fn config(&self, name: &str, backup: &str, links: &[(&str, &str)]) {
        let mut yaml = format!("backup_directory: {backup}\nsymlinks:\n");
        for (source, destination) in links {
            // Double-quoted JSON strings are valid YAML, including spaces
            // and backslashes in platform-specific test paths.
            let source = serde_json::to_string(source).unwrap();
            let destination = serde_json::to_string(destination).unwrap();
            yaml.push_str(&format!("  {source}: {destination}\n"));
        }
        self.write(name, &yaml);
    }

    pub fn command(&self) -> Command {
        let mut cmd = command_with_home(&self.path("home"));
        cmd.current_dir(self.root());
        cmd
    }

    pub fn run(&self, args: &[&str]) -> Output {
        self.command().args(args).output().unwrap()
    }

    #[track_caller]
    pub fn rejects_without_changes(&self, configs: &[&str], reason: &str) {
        let before = snapshot(self.root());
        for args in [&["--dry-run"][..], &["--check"], &[]] {
            let output = self.command().args(args).args(configs).output().unwrap();
            let text = diagnostic(&output);
            assert_eq!(output.status.code(), Some(1), "{args:?}: {text}");
            assert!(
                text.to_lowercase().contains(&reason.to_lowercase()),
                "{args:?}: expected {reason:?} in {text}"
            );
            assert_eq!(snapshot(self.root()), before, "{args:?} changed files");
        }
    }

    pub fn entries(&self, name: &str) -> Vec<PathBuf> {
        let mut paths: Vec<_> = fs::read_dir(self.path(name))
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        paths.sort();
        paths
    }
}

fn command_with_home(home: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_dot-conf"));
    cmd.env("HOME", home)
        .env("USERPROFILE", home)
        .env_remove("HOMEDRIVE")
        .env_remove("HOMEPATH")
        .env_remove("RUST_LOG")
        .env_remove("CLICOLOR_FORCE");
    cmd
}

fn diagnostic(output: &Output) -> String {
    format!(
        "{}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

#[track_caller]
pub fn assert_success(output: &Output) {
    assert!(output.status.success(), "{}", diagnostic(output));
}

#[track_caller]
pub fn assert_failure(output: &Output) {
    assert!(!output.status.success(), "{}", diagnostic(output));
}

pub fn current_test_hostname() -> String {
    hostname::get().unwrap().into_string().unwrap()
}

pub fn non_matching_hostname() -> &'static str {
    if current_test_hostname()
        .split('.')
        .next()
        .unwrap()
        .eq_ignore_ascii_case("unmatched-host")
    {
        "other-host"
    } else {
        "unmatched-host"
    }
}

#[derive(Debug, Eq, PartialEq)]
pub enum Entry {
    File(Vec<u8>),
    Directory,
    Symlink(OsString),
    Special,
}

// Never follow symlinks. Capture their raw spelling so even an equivalent
// replacement or a failed attempt that leaves an empty directory is visible.
pub fn snapshot(root: &Path) -> BTreeMap<PathBuf, Entry> {
    fn visit(root: &Path, dir: &Path, entries: &mut BTreeMap<PathBuf, Entry>) {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            let kind = entry.file_type().unwrap();
            let state = if kind.is_symlink() {
                Entry::Symlink(fs::read_link(&path).unwrap().into_os_string())
            } else if kind.is_dir() {
                visit(root, &path, entries);
                Entry::Directory
            } else if kind.is_file() {
                Entry::File(fs::read(&path).unwrap())
            } else {
                Entry::Special
            };
            entries.insert(path.strip_prefix(root).unwrap().to_owned(), state);
        }
    }
    let mut entries = BTreeMap::new();
    visit(root, root, &mut entries);
    entries
}
