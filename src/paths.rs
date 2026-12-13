//! Resolve user paths and identify entries through parent aliases. A link
//! and the file it points to must remain distinct during replacement.
use crate::display::Printable;
use anyhow::{bail, Context, Result};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

pub(super) fn resolve(base: &Path, path: &Path, role: &str) -> Result<PathBuf> {
    resolve_against(base, path)
        .with_context(|| format!("failed resolving {role} {}", path.printable()))
}

pub(super) fn validate_destination_name(path: &Path) -> Result<()> {
    // Trailing separators and "." force the OS to follow an existing
    // directory symlink. They cannot name the new directory entry.
    let name = path.to_string_lossy();
    if !name.is_empty()
        && matches!(
            name.rsplit(std::path::is_separator).next(),
            Some("" | "." | "..")
        )
    {
        bail!(
            "destination {} must end in a link name (remove the trailing separator, . or ..)",
            path.printable()
        );
    }
    Ok(())
}

fn resolve_against(base: &Path, path: &Path) -> Result<PathBuf> {
    if path.as_os_str().to_string_lossy().trim().is_empty() {
        bail!("path must not be empty or blank");
    }
    if path.as_os_str().as_encoded_bytes().contains(&0) {
        bail!("path contains a null byte");
    }
    let expanded = expand_tilde(path, std::env::home_dir().as_deref())?;
    #[cfg(windows)]
    validate_windows_path(&expanded)?;
    let resolved = if expanded.is_absolute() {
        expanded
    } else {
        base.join(expanded)
    };
    // The OS interprets relative symlink targets from the destination's
    // parent, not from the base supplied to from_yaml_str.
    Ok(std::path::absolute(resolved)?)
}

#[cfg(windows)]
fn validate_windows_path(path: &Path) -> Result<()> {
    use std::path::{Component, Prefix};
    let mut components = path.components().peekable();
    while let Some(component) = components.next() {
        match component {
            Component::Prefix(prefix)
                if !path.has_root()
                    || matches!(prefix.kind(), Prefix::DeviceNS(_) | Prefix::Verbatim(_)) =>
            {
                bail!(
                    "use an absolute drive or network path: {}",
                    path.printable()
                )
            }
            Component::Normal(name) => {
                validate_windows_name(&name.to_string_lossy(), components.peek().is_none())
                    .with_context(|| format!("invalid path {}", path.printable()))?;
            }
            _ => {}
        }
    }
    Ok(())
}

#[cfg(any(windows, test))]
fn validate_windows_name(name: &str, final_component: bool) -> Result<()> {
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end_matches(' ');
    let short = stem.rsplit_once('~').is_some_and(|(_, suffix)| {
        !suffix.is_empty() && suffix.bytes().all(|byte| byte.is_ascii_digit())
    });
    // Existing parent aliases (including those in Windows' own TEMP path)
    // are resolved by entry. Never replace a short-name alias itself.
    if name.ends_with(['.', ' ']) || (final_component && short) {
        bail!("Windows paths must use long filenames without trailing dots or spaces");
    }
    let upper = stem.to_ascii_uppercase();
    let numbered_device = upper
        .strip_prefix("COM")
        .or_else(|| upper.strip_prefix("LPT"))
        .is_some_and(|suffix| {
            matches!(
                suffix,
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        });
    if numbered_device
        || matches!(
            upper.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        )
    {
        bail!("reserved Windows device name");
    }
    if name.contains(['<', '>', ':', '"', '|', '?', '*']) || name.chars().any(|ch| ch < ' ') {
        bail!("invalid Windows filename character");
    }
    Ok(())
}

fn expand_tilde(path: &Path, home: Option<&Path>) -> Result<PathBuf> {
    let mut components = path.components();
    let Some(first) = components.next() else {
        bail!("path must not be empty");
    };
    if first.as_os_str() == "~" {
        let home = home
            .filter(|path| path.is_absolute())
            .context("cannot expand ~: current user's home directory is unavailable or relative")?;
        let suffix = components.as_path();
        return Ok(if suffix.as_os_str().is_empty() {
            home.to_owned()
        } else {
            home.join(suffix)
        });
    }
    if first.as_os_str().to_string_lossy().starts_with('~') {
        bail!(
            "unsupported home path {}; use ~ or ~/ for the current user",
            path.printable()
        );
    }
    Ok(path.to_path_buf())
}

/// Identity of an entry, following its parents but never its final symlink.
pub(super) struct Entry {
    pub path: PathBuf,
    pub is_symlink: bool,
}

pub(super) fn entry_key(path: &Path) -> Result<PathBuf> {
    Ok(identity_key(entry(path)?.path))
}

pub(super) fn entry(path: &Path) -> Result<Entry> {
    // A trailing slash would make even symlink_metadata follow the final
    // symlink. Inspect the entry without changing the user's actual path.
    let path = path.components().as_path();
    let metadata = entry_metadata(path)?;
    let is_symlink = metadata.as_ref().is_some_and(fs::Metadata::is_symlink);
    let resolved = if (!is_symlink && metadata.is_some()) || path.file_name().is_none() {
        path.canonicalize()
            .with_context(|| format!("failed resolving {}", path.printable()))?
    } else {
        resolve_parent(path)?
    };
    Ok(Entry {
        path: resolved,
        is_symlink,
    })
}

pub(super) fn entry_metadata(path: &Path) -> Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => Ok(Some(metadata)),
        Err(err) if matches!(err.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            Ok(None)
        }
        Err(err) => Err(err).with_context(|| format!("failed inspecting {}", path.printable())),
    }
}

fn resolve_parent(path: &Path) -> Result<PathBuf> {
    let parent = path.parent().context("path has no parent")?;
    let (ancestor, real) = existing_ancestor(parent, Path::canonicalize)?;
    Ok(real.join(path.strip_prefix(ancestor)?))
}

// Both identity and permission checks need the nearest existing ancestor.
// A broken symlink or ".." through a missing directory is never creatable.
pub(super) fn existing_ancestor<T>(
    path: &Path,
    inspect: impl Fn(&Path) -> std::io::Result<T>,
) -> Result<(&Path, T)> {
    for candidate in path.ancestors() {
        match inspect(candidate) {
            Ok(value) => return Ok((candidate, value)),
            Err(err) if matches!(err.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
                if entry_metadata(candidate)?.is_some() {
                    bail!("dangling parent symlink {}", candidate.printable());
                }
                if candidate.file_name().is_none() {
                    bail!("cannot resolve missing parent {}", candidate.printable());
                }
            }
            Err(err) => {
                return Err(err)
                    .with_context(|| format!("failed inspecting {}", candidate.printable()))
            }
        }
    }
    bail!("path has no existing parent: {}", path.printable())
}

// macOS and Windows configs reject case/Unicode aliases conservatively, including
// absent destinations, so the first created link cannot hide the second mapping.
pub(super) fn identity_key(path: PathBuf) -> PathBuf {
    #[cfg(any(target_os = "macos", windows))]
    {
        use caseless::Caseless;
        use unicode_normalization::UnicodeNormalization;
        PathBuf::from(
            path.to_string_lossy()
                .nfd()
                .default_case_fold()
                .nfd()
                .collect::<String>(),
        )
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        path
    }
}

pub(super) fn symlink_target(destination: &Path) -> Result<PathBuf> {
    let target = fs::read_link(destination)
        .with_context(|| format!("failed reading symlink {}", destination.printable()))?;
    Ok(resolve_target(destination, &target))
}

pub(super) fn resolve_target(link: &Path, target: &Path) -> PathBuf {
    // Joining an absolute target leaves it unchanged.
    link.parent().unwrap_or(Path::new(".")).join(target)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn expand_tilde_preserves_non_utf8_suffix() {
        use std::ffi::OsString;
        use std::os::unix::ffi::{OsStrExt, OsStringExt};

        let path = PathBuf::from(OsString::from_vec(b"~/foo\xffbar".to_vec()));
        let expanded = expand_tilde(&path, Some(Path::new("/tmp/home"))).unwrap();

        assert_eq!(expanded.as_os_str().as_bytes(), b"/tmp/home/foo\xffbar");
    }

    #[test]
    fn windows_device_names_and_alternate_streams_are_not_link_names() {
        for name in [
            "nul",
            "CoN.txt",
            "aux .log",
            "COM1",
            "lpt².txt",
            "file:stream",
            "file?",
            "bad.",
            "dir ",
        ] {
            assert!(validate_windows_name(name, true).is_err(), "{name}");
            assert!(validate_windows_name(name, false).is_err(), "{name}");
        }
        for name in [
            ".gitconfig",
            "console",
            "compute",
            "COM10.txt",
            "含空格 的文件",
        ] {
            assert!(validate_windows_name(name, true).is_ok(), "{name}");
        }
        assert!(validate_windows_name("SHORT~1.ini", true).is_err());
        assert!(validate_windows_name("RUNNER~1", false).is_ok());
    }

    #[cfg(windows)]
    #[test]
    fn expand_tilde_accepts_windows_separator() {
        let expanded =
            expand_tilde(Path::new("~\\AppData"), Some(Path::new("C:\\Users\\ben"))).unwrap();

        assert_eq!(expanded, PathBuf::from("C:\\Users\\ben\\AppData"));
    }
}
