//! Replacement and recovery for one directory entry at a time.
use super::{create_symlink, symlink_backup_target, LinkPreview, LinkPreviewState};
use crate::display::Printable;
use anyhow::{bail, Context, Result};
use std::collections::hash_map::DefaultHasher;
use std::fs;
use std::hash::{Hash, Hasher};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::time::SystemTime;
use time::{format_description::well_known::Rfc3339, OffsetDateTime};

pub(super) fn replace(backup_directory: &Path, link: &LinkPreview, parent: &Path) -> Result<()> {
    // Check symlink support and privileges before moving the original. Staging
    // beside the destination keeps the final rename on the same filesystem.
    let mut builder = tempfile::Builder::new();
    builder.prefix(".dot-conf-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    let stage = builder
        .tempdir_in(parent)
        .with_context(|| format!("cannot stage a link in {}", parent.printable()))?;
    let staged = stage.path().join("link");
    create_symlink(&link.source, &staged)?;

    let backup = unique_backup_path(backup_directory, &link.destination)?;
    install_replacement(link, &backup, &staged)
}

enum Saved {
    File,
    Directory,
    Symlink {
        original_target: PathBuf,
        kind: SymlinkKind,
    },
}

fn install_replacement(link: &LinkPreview, backup: &Path, staged: &Path) -> Result<()> {
    let destination = &link.destination;
    let saved = save(link, backup).with_context(|| {
        format!(
            "failed backing up {} to {}",
            destination.printable(),
            backup.printable()
        )
    })?;
    if let Err(error) = rename_new(staged, destination) {
        // A concurrent writer may now own the name. Recovery must never
        // overwrite that entry or discard the only remaining backup.
        return match saved.restore(backup, destination) {
            Ok(()) => Err(error).context("could not install the link. Restored the original"),
            Err(restore) => Err(error).with_context(|| format!(
                "could not install the link or restore the original ({restore:#}). Check the backup at {}",
                backup.printable()
            )),
        };
    }
    log::info!(
        "backed up {} -> {}",
        destination.printable(),
        backup.printable()
    );
    Ok(())
}

fn save(link: &LinkPreview, backup: &Path) -> Result<Saved> {
    let destination = &link.destination;
    let metadata = fs::symlink_metadata(destination)?;
    match &link.state {
        LinkPreviewState::ReplaceFile { .. } if metadata.is_file() => {
            move_file(destination, backup)?;
            Ok(Saved::File)
        }
        LinkPreviewState::ReplaceDirectory { .. } if metadata.is_dir() => {
            rename_new(destination, backup)?;
            Ok(Saved::Directory)
        }
        LinkPreviewState::ReplaceSymlink { target, .. }
            if metadata.is_symlink() && symlink_backup_target(destination)? == *target =>
        {
            let original_target = fs::read_link(destination)?;
            let kind = symlink_kind(&metadata);
            create_symlink_with_kind(target, backup, kind)?;
            remove_symlink(destination, kind)?;
            Ok(Saved::Symlink {
                original_target,
                kind,
            })
        }
        _ => bail!("destination changed during planning. Review it with --dry-run"),
    }
}

impl Saved {
    fn restore(self, backup: &Path, destination: &Path) -> Result<()> {
        match self {
            Self::File => move_file(backup, destination),
            Self::Directory => Ok(rename_new(backup, destination)?),
            Self::Symlink {
                original_target,
                kind,
            } => {
                create_symlink_with_kind(&original_target, destination, kind)?;
                remove_symlink(backup, kind)
            }
        }
    }
}

// std::fs::rename can overwrite an existing destination. Use the platform's
// exclusive rename for backups, installation and recovery on release targets.
#[cfg(any(target_os = "linux", target_os = "android", target_os = "macos"))]
fn rename_new(source: &Path, destination: &Path) -> io::Result<()> {
    use rustix::fs::{renameat_with, RenameFlags, CWD};
    Ok(renameat_with(
        CWD,
        source,
        CWD,
        destination,
        RenameFlags::NOREPLACE,
    )?)
}

#[cfg(windows)]
fn rename_new(source: &Path, destination: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::MoveFileExW;

    fn wide(path: &Path) -> io::Result<Vec<u16>> {
        // Canonicalize only the parent for long path support. The last entry
        // may itself be a link or may not exist yet.
        let parent = path
            .parent()
            .ok_or(ErrorKind::InvalidInput)?
            .canonicalize()?;
        let name = path.file_name().ok_or(ErrorKind::InvalidInput)?;
        Ok(parent
            .join(name)
            .as_os_str()
            .encode_wide()
            .chain([0])
            .collect())
    }
    let source = wide(source)?;
    let destination = wide(destination)?;
    // SAFETY: both buffers are NUL-terminated and live for the entire call.
    // Zero flags means MOVEFILE_REPLACE_EXISTING is deliberately absent.
    if unsafe { MoveFileExW(source.as_ptr(), destination.as_ptr(), 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(any(
    target_os = "linux",
    target_os = "android",
    target_os = "macos",
    windows
)))]
fn rename_new(source: &Path, destination: &Path) -> io::Result<()> {
    match fs::symlink_metadata(destination) {
        Ok(_) => Err(ErrorKind::AlreadyExists.into()),
        Err(err) if err.kind() == ErrorKind::NotFound => fs::rename(source, destination),
        Err(err) => Err(err),
    }
}

fn move_file(source: &Path, destination: &Path) -> Result<()> {
    match rename_new(source, destination) {
        Ok(()) => return Ok(()),
        Err(err) if err.kind() == ErrorKind::CrossesDevices => {}
        Err(err) => return Err(err.into()),
    }
    // Copy into a private temporary file. Partial data is never published as
    // a backup and a late collision cannot truncate someone else's file.
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let mut input = options.open(source)?;
    let metadata = input.metadata()?;
    if !metadata.is_file() {
        bail!("{} is no longer a regular file", source.printable());
    }
    let parent = destination.parent().context("missing file parent")?;
    let mut copy = tempfile::NamedTempFile::new_in(parent)?;
    if io::copy(&mut input, copy.as_file_mut())? != metadata.len() {
        bail!("{} changed while being copied", source.printable());
    }
    let permissions = metadata.permissions();
    #[cfg(unix)]
    let permissions = {
        use std::os::unix::fs::PermissionsExt;
        // The copy can have a different owner. Never transfer set-ID bits.
        fs::Permissions::from_mode(permissions.mode() & 0o777)
    };
    copy.as_file().set_permissions(permissions)?;
    copy.as_file().sync_all()?;
    let current = fs::symlink_metadata(source)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if (current.dev(), current.ino()) != (metadata.dev(), metadata.ino()) {
            bail!("{} was replaced while being copied", source.printable());
        }
    }
    if !current.is_file()
        || current.len() != metadata.len()
        || current.modified()? != metadata.modified()?
    {
        bail!("{} changed while being copied", source.printable());
    }
    copy.persist_noclobber(destination)
        .map_err(|err| err.error)?;
    fs::remove_file(source).with_context(|| format!("failed removing {}", source.printable()))?;
    Ok(())
}

fn unique_backup_path(backup_directory: &Path, destination: &Path) -> Result<PathBuf> {
    let mut dirs = fs::DirBuilder::new();
    dirs.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        dirs.mode(0o700);
    }
    dirs.create(backup_directory)
        .with_context(|| format!("failed creating {}", backup_directory.printable()))?;

    let timestamp = backup_timestamp(SystemTime::now())?;
    let name = backup_name(destination);
    let hash = path_hash(destination);
    let backup = backup_directory.join(format!("{name}.{timestamp}.{hash:016x}.bak"));

    match fs::symlink_metadata(&backup) {
        Ok(_) => bail!("backup path {} already exists", backup.printable()),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(backup),
        Err(err) => Err(err).with_context(|| format!("failed inspecting {}", backup.printable())),
    }
}

fn backup_timestamp(now: SystemTime) -> Result<String> {
    let timestamp = OffsetDateTime::from(now)
        .format(&Rfc3339)
        .context("failed formatting backup timestamp")?;
    Ok(timestamp.replace(':', "-"))
}

fn backup_name(destination: &Path) -> String {
    let raw = destination
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("backup");
    let sanitized: String = raw
        .chars()
        // Each sanitized character fits in one byte. Reserve space for the
        // timestamp, hash and extension within a 255-byte component.
        .take(200)
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_') {
                ch
            } else {
                '_'
            }
        })
        .collect();

    if sanitized.is_empty() {
        "backup".to_string()
    } else {
        sanitized
    }
}

fn path_hash(path: &Path) -> u64 {
    let mut hasher = DefaultHasher::new();
    path.hash(&mut hasher);
    hasher.finish()
}

#[derive(Clone, Copy)]
enum SymlinkKind {
    File,
    #[cfg(windows)]
    Dir,
}

#[cfg(windows)]
fn symlink_kind(metadata: &fs::Metadata) -> SymlinkKind {
    use std::os::windows::fs::FileTypeExt;

    if metadata.file_type().is_symlink_dir() {
        SymlinkKind::Dir
    } else {
        SymlinkKind::File
    }
}

#[cfg(not(windows))]
fn symlink_kind(_metadata: &fs::Metadata) -> SymlinkKind {
    SymlinkKind::File
}

fn create_symlink_with_kind(source: &Path, destination: &Path, kind: SymlinkKind) -> Result<()> {
    let result = match kind {
        SymlinkKind::File => symlink::symlink_file(source, destination),
        #[cfg(windows)]
        SymlinkKind::Dir => symlink::symlink_dir(source, destination),
    };
    result.with_context(|| {
        format!(
            "failed to create symlink {} -> {}",
            destination.printable(),
            source.printable()
        )
    })
}

fn remove_symlink(path: &Path, kind: SymlinkKind) -> Result<()> {
    // The existing link metadata carries the Windows file/dir distinction even
    // for dangling links, so reuse it instead of probing the target.
    let result = match kind {
        SymlinkKind::File => symlink::remove_symlink_file(path),
        #[cfg(windows)]
        SymlinkKind::Dir => symlink::remove_symlink_dir(path),
    };
    result.with_context(|| format!("failed removing {}", path.printable()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::LinkScope;

    fn replacement(dir: &Path, state: LinkPreviewState) -> LinkPreview {
        LinkPreview {
            scope: LinkScope::User,
            source: dir.join("source"),
            destination: dir.join("target"),
            state,
        }
    }

    #[test]
    fn failed_installation_restores_files_and_directories() {
        for directory in [false, true] {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path();
            let backup = root.join("backup");
            let state = if directory {
                LinkPreviewState::ReplaceDirectory {
                    backup_directory: root.to_owned(),
                }
            } else {
                LinkPreviewState::ReplaceFile {
                    backup_directory: root.to_owned(),
                }
            };
            let link = replacement(root, state);
            let original = if directory {
                fs::create_dir(&link.destination).unwrap();
                link.destination.join("keep")
            } else {
                link.destination.clone()
            };
            fs::write(&original, "old").unwrap();
            let err = install_replacement(&link, &backup, &root.join("vanished")).unwrap_err();
            assert!(format!("{err:#}").contains("Restored the original"));
            assert_eq!(fs::read_to_string(original).unwrap(), "old");
            assert!(!backup.exists());
        }
    }

    #[cfg(unix)]
    #[test]
    fn failed_installation_restores_the_raw_relative_symlink() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let link = replacement(
            root,
            LinkPreviewState::ReplaceSymlink {
                backup_directory: root.to_owned(),
                target: root.join("missing"),
            },
        );
        std::os::unix::fs::symlink("missing", &link.destination).unwrap();
        let backup = root.join("backup");
        assert!(install_replacement(&link, &backup, &root.join("vanished")).is_err());
        assert_eq!(
            fs::read_link(link.destination).unwrap(),
            Path::new("missing")
        );
        assert!(!backup.is_symlink());
    }

    #[test]
    fn backup_and_recovery_cannot_overwrite_another_entry() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let link = replacement(
            root,
            LinkPreviewState::ReplaceFile {
                backup_directory: root.to_owned(),
            },
        );
        let backup = root.join("backup");
        fs::write(&link.destination, "current").unwrap();
        fs::write(&backup, "preserve backup").unwrap();
        assert!(save(&link, &backup).is_err());
        assert!(Saved::File.restore(&backup, &link.destination).is_err());
        assert_eq!(fs::read_to_string(backup).unwrap(), "preserve backup");
        assert_eq!(fs::read_to_string(link.destination).unwrap(), "current");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn cross_device_file_backup_preserves_contents_and_permissions() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let source_dir = tempfile::tempdir().unwrap();
        let Ok(backup_dir) = tempfile::tempdir_in("/dev/shm") else {
            return;
        };
        if source_dir.path().metadata().unwrap().dev()
            == backup_dir.path().metadata().unwrap().dev()
        {
            return;
        }
        let source = source_dir.path().join("existing");
        let backup = backup_dir.path().join("saved");
        fs::write(&source, "private data").unwrap();
        fs::set_permissions(&source, fs::Permissions::from_mode(0o4640)).unwrap();
        move_file(&source, &backup).unwrap();
        assert!(!source.exists());
        assert_eq!(fs::read_to_string(&backup).unwrap(), "private data");
        assert_eq!(fs::metadata(&backup).unwrap().mode() & 0o777, 0o640);
        fs::write(&source, "another file").unwrap();
        assert!(move_file(&source, &backup).is_err());
        assert_eq!(fs::read_to_string(&backup).unwrap(), "private data");
        assert_eq!(fs::read_to_string(&source).unwrap(), "another file");
        assert_eq!(fs::read_dir(backup_dir.path()).unwrap().count(), 1);
    }
}
