//! Gate writes on a complete, current plan. Recovery is per entry.
mod backup;
use crate::display::Printable;
use crate::inspect::inspect_destination;
use crate::paths::resolve;
use crate::{DotConf, LinkPreview, LinkPreviewState, Scope};
use anyhow::{bail, Context, Result};
use std::fs;
use std::io::Write;
use std::path::Path;

impl DotConf {
    /// Create a starter YAML file with no active links. Resolve the filename
    /// like [`Self::from_yaml_file`] and never overwrite an existing entry.
    pub fn write_starter(path: impl AsRef<Path>) -> Result<()> {
        let file = resolve(&std::env::current_dir()?, path.as_ref(), "config file")?;
        let parent = file
            .parent()
            .context("config file has no parent directory")?;
        let mut staged = tempfile::NamedTempFile::new_in(parent)
            .with_context(|| format!("cannot create a config file in {}", parent.printable()))?;
        staged
            .write_all(include_bytes!("starter.yaml"))
            .with_context(|| format!("failed writing {}", file.printable()))?;
        staged
            .persist_noclobber(&file)
            .map_err(|error| error.error)
            .with_context(|| {
                format!(
                    "cannot create {}. Choose a new file or edit the existing config",
                    file.printable()
                )
            })?;
        Ok(())
    }

    /// Apply a group of configurations in system-first order. Preflight all
    /// selected links before the first write. Later runtime errors do not undo
    /// changes already made to earlier links.
    pub fn apply_configs(configs: &[&Self], scope: Scope) -> Result<()> {
        let plan = Self::plan(configs, scope)?;
        let mut blockers = Vec::new();
        for item in &plan.links {
            if let Err(error) = item.preview.ensure_applicable() {
                let config = configs[item.config_index];
                let label = config
                    .config_file
                    .as_ref()
                    .map(|file| format!("{}: ", file.printable()))
                    .unwrap_or_default();
                blockers.push(format!("  {label}{error:#}"));
            }
        }
        if !blockers.is_empty() {
            bail!(
                "no files changed. Resolve the following before applying:\n{}",
                blockers.join("\n")
            );
        }
        for skipped in &plan.skipped {
            log::info!(
                "skipped {} (host filter: {})",
                skipped.source.printable(),
                skipped.hosts.join(", ").printable()
            );
        }
        for item in &plan.links {
            let config = configs[item.config_index];
            config.apply_link(&item.preview).with_context(|| {
                let file = config
                    .config_file
                    .as_ref()
                    .map(|path| format!(" in {}", path.printable()))
                    .unwrap_or_default();
                format!("applying {}{file}", item.preview.destination.printable())
            })?;
        }
        Ok(())
    }

    fn apply_link(&self, preview: &LinkPreview) -> Result<()> {
        // Check again immediately before each mutation. Never back up a new
        // arrival if the plan said we would create a link in an empty slot.
        let state = inspect_destination(
            &self.backup_directory,
            &preview.source,
            &preview.destination,
        )?;
        if state == LinkPreviewState::MissingSource {
            bail!("source missing: {}", preview.source.printable());
        }
        if state == LinkPreviewState::Unchanged {
            log::info!(
                "unchanged {} -> {}",
                preview.destination.printable(),
                preview.source.printable()
            );
            return Ok(());
        }
        if state != preview.state {
            bail!(
                "{} changed during planning. Review the new state with --dry-run",
                preview.destination.printable()
            );
        }
        let parent = preview
            .destination
            .parent()
            .context("destination has no parent")?;
        fs::create_dir_all(parent)
            .with_context(|| format!("failed creating {}", parent.printable()))?;
        if state == LinkPreviewState::Create {
            create_symlink(&preview.source, &preview.destination, None)?;
        } else {
            backup::replace(&self.backup_directory, preview, parent)?;
        }
        log::info!(
            "linked {} -> {}",
            preview.destination.printable(),
            preview.source.printable()
        );
        Ok(())
    }
}

// A backup must retain the original Windows link kind even for a dangling
// link. For new links only, derive the kind from the existing source.
fn create_symlink(
    target: &Path,
    destination: &Path,
    _original: Option<fs::FileType>,
) -> Result<()> {
    #[cfg(unix)]
    let result = std::os::unix::fs::symlink(target, destination);
    #[cfg(windows)]
    let result = {
        use std::os::windows::fs::{symlink_dir, symlink_file, FileTypeExt};
        let directory = match _original {
            Some(kind) => kind.is_symlink_dir(),
            None => target.metadata()?.is_dir(),
        };
        if directory {
            symlink_dir(target, destination)
        } else {
            symlink_file(target, destination)
        }
    };
    result.with_context(|| {
        format!(
            "failed to create symlink {} -> {}",
            destination.printable(),
            target.printable()
        )
    })
}
