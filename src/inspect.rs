//! Read-only checks for one link, shared by planning and the last check
//! immediately before applying a change.
use crate::display::Printable;
use crate::paths::{identity_key, path_identity, symlink_backup_target};
use crate::LinkPreviewState;
use anyhow::{bail, Context, Result};

#[cfg(unix)]
use rustix::fs::{accessat, Access, AtFlags, CWD};
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

pub(super) fn inspect_destination(
    backup_directory: &Path,
    source: &Path,
    destination: &Path,
) -> Result<LinkPreviewState> {
    let source_metadata = match fs::metadata(source) {
        Ok(metadata) => metadata,
        Err(err) if err.kind() == ErrorKind::NotFound => {
            return Ok(LinkPreviewState::MissingSource)
        }
        Err(err) => {
            return Err(err)
                .with_context(|| format!("failed inspecting source {}", source.printable()))
        }
    };
    if source_metadata.is_dir() {
        let source_id = identity_key(source.canonicalize()?);
        if identity_key(path_identity(destination)?).starts_with(&source_id) {
            bail!(
                "destination {} is inside source directory {}",
                destination.printable(),
                source.printable()
            );
        }
    }
    let metadata = match fs::symlink_metadata(destination) {
        Ok(metadata) => metadata,
        Err(err) if matches!(err.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            validate_directory_creatable(
                destination.parent().context("destination has no parent")?,
            )
            .context("destination parent")?;
            return Ok(LinkPreviewState::Create);
        }
        Err(err) => {
            return Err(err).with_context(|| {
                format!("failed inspecting destination {}", destination.printable())
            })
        }
    };
    let target = if metadata.file_type().is_symlink() {
        let target = symlink_backup_target(destination)?;
        if path_resolves_to_same_file(&target, source)? {
            return Ok(LinkPreviewState::Unchanged);
        }
        Some(target)
    } else {
        None
    };
    if !(metadata.is_file() || metadata.is_dir() || target.is_some()) {
        bail!("destination exists and is not a file/directory/symlink");
    }
    let backup_metadata =
        validate_directory_creatable(backup_directory).context("backup directory")?;
    let parent = destination.parent().context("destination has no parent")?;
    let parent_metadata = validate_directory_creatable(parent).context("destination parent")?;
    validate_backup(
        backup_directory,
        destination,
        &metadata,
        &backup_metadata,
        &parent_metadata,
    )?;
    let backup_directory = backup_directory.to_path_buf();
    Ok(if let Some(target) = target {
        LinkPreviewState::ReplaceSymlink {
            backup_directory,
            target,
        }
    } else if metadata.is_dir() {
        LinkPreviewState::ReplaceDirectory { backup_directory }
    } else {
        LinkPreviewState::ReplaceFile { backup_directory }
    })
}

fn validate_directory_creatable(path: &Path) -> Result<fs::Metadata> {
    for candidate in path.ancestors() {
        match fs::metadata(candidate) {
            Ok(metadata) => {
                if !metadata.is_dir() {
                    bail!("{} exists and is not a directory", candidate.printable());
                }
                directory_is_writable(candidate, &metadata)?;
                return Ok(metadata);
            }
            Err(err) if err.kind() == ErrorKind::NotFound => {
                match fs::symlink_metadata(candidate) {
                    Ok(_) => bail!("{} exists and is not a directory", candidate.printable()),
                    Err(err) if err.kind() == ErrorKind::NotFound => {}
                    Err(err) => {
                        return Err(err).with_context(|| {
                            format!("failed inspecting {}", candidate.printable())
                        })
                    }
                }
            }
            Err(err) => {
                return Err(err)
                    .with_context(|| format!("failed inspecting {}", candidate.printable()))
            }
        }
    }
    bail!("no existing parent for {}", path.printable())
}

#[cfg(unix)]
fn validate_backup(
    backup_directory: &Path,
    destination: &Path,
    metadata: &fs::Metadata,
    backup_metadata: &fs::Metadata,
    parent_metadata: &fs::Metadata,
) -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    let euid = rustix::process::geteuid().as_raw();
    if !sticky_directory_allows_replacement(
        parent_metadata.mode(),
        parent_metadata.uid(),
        metadata.uid(),
        euid,
    ) {
        bail!(
            "destination parent is sticky and the current user does not own {}",
            destination.printable()
        );
    }
    if metadata.dev() != backup_metadata.dev() && !metadata.file_type().is_symlink() {
        if metadata.is_dir() {
            bail!(
                "cannot move directory {} across filesystems to {}",
                destination.printable(),
                backup_directory.printable()
            );
        }
        accessat(CWD, destination, Access::READ_OK, AtFlags::EACCESS)
            .context("cross-device file backup requires read access")?;
    }
    Ok(())
}

#[cfg(not(unix))]
fn validate_backup(
    _: &Path,
    _: &Path,
    _: &fs::Metadata,
    _: &fs::Metadata,
    _: &fs::Metadata,
) -> Result<()> {
    Ok(())
}

#[cfg(unix)]
fn sticky_directory_allows_replacement(
    parent_mode: u32,
    parent_uid: u32,
    destination_uid: u32,
    euid: u32,
) -> bool {
    parent_mode & 0o1000 == 0 || euid == 0 || destination_uid == euid || parent_uid == euid
}

#[cfg(unix)]
fn directory_is_writable(path: &Path, _: &fs::Metadata) -> Result<()> {
    accessat(
        CWD,
        path,
        Access::WRITE_OK | Access::EXEC_OK,
        AtFlags::EACCESS,
    )
    .with_context(|| format!("{} is not writable or searchable", path.printable()))
}

#[cfg(not(unix))]
fn directory_is_writable(path: &Path, metadata: &fs::Metadata) -> Result<()> {
    if metadata.permissions().readonly() {
        bail!("{} is not writable", path.printable());
    }
    Ok(())
}

fn path_resolves_to_same_file(left: &Path, right: &Path) -> Result<bool> {
    match left.canonicalize() {
        Ok(left) => Ok(left
            == right
                .canonicalize()
                .with_context(|| format!("failed resolving {}", right.printable()))?),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err)
            .with_context(|| format!("failed resolving symlink target {}", left.printable())),
    }
}

#[cfg(unix)]
#[test]
fn sticky_directory_replacement_requires_entry_or_directory_owner() {
    for (user, allowed) in [(1002, false), (1001, true), (1000, true), (0, true)] {
        assert_eq!(
            sticky_directory_allows_replacement(0o1777, 1000, 1001, user),
            allowed
        );
    }
    assert!(sticky_directory_allows_replacement(0o777, 1000, 1001, 1002));
}
