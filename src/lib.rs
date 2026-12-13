#![deny(missing_docs)]
#![cfg_attr(unix, forbid(unsafe_code))]
//! Manage symlinks from one or more YAML configurations.
//!
//! [`DotConf::from_yaml_file`] resolves paths when it reads a file.
//! [`DotConf::plan`] checks all selected links together without writing.
//! [`DotConf::apply_configs`] builds a fresh plan and checks every entry
//! before the first change. A saved preview cannot be executed.
//!
//! ```
//! use dot_conf::{DotConf, LinkPreviewState, Scope};

//!
//! # fn main() -> anyhow::Result<()> {
//! let dir = tempfile::tempdir()?;
//! std::fs::write(dir.path().join("vimrc"), "set number")?;
//! let config = DotConf::from_yaml_str(
//!     "backup_directory: saved\nsymlinks:\n  vimrc: home/.vimrc\n",
//!     dir.path(), dir.path(),
//! )?;
//! let plan = DotConf::plan(&[&config], Scope::User)?;
//! assert_eq!(plan.links[0].preview.state, LinkPreviewState::Create);
//! assert!(!dir.path().join("home").exists());
//! # Ok(())
//! # }
//! ```

mod apply;
mod config;
mod display;
mod inspect;
mod paths;
mod plan;
mod validate;

pub use plan::{LinkPlan, PlannedLink, SkippedSource};

use anyhow::{bail, Result};
use display::Printable;
use serde::Serialize;
use std::collections::BTreeMap;
use std::path::PathBuf;

/// Which configured links to apply.
///
/// [`Scope::All`] applies system links first, so a system-link failure aborts
/// before user state is touched. That ordering is part of the failure behavior
/// covered by integration tests.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    /// Apply system links, then user links.
    All,
    /// Apply user links only.
    User,
    /// Apply system links only.
    #[serde(rename = "system")]
    Sys,
}

/// Which section a link came from.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum LinkScope {
    /// A link from the `symlinks` section.
    User,
    /// A link from the `sys_symlinks` section.
    System,
}

/// A non-mutating preview of a configured link.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct LinkPreview {
    /// Whether the link came from `symlinks` or `sys_symlinks`.
    pub scope: LinkScope,
    /// The resolved source path.
    pub source: PathBuf,
    /// The resolved destination path.
    pub destination: PathBuf,
    /// What applying this link would do.
    #[serde(flatten)]
    pub state: LinkPreviewState,
}

/// The result of inspecting one configured link without applying it.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum LinkPreviewState {
    /// The source path is missing, so the link cannot be applied.
    MissingSource,
    /// The destination is absent, so a new symlink would be created.
    Create,
    /// The destination already links to the configured source.
    Unchanged,
    /// The destination is a file and would be backed up before replacement.
    ReplaceFile {
        /// The directory where the existing file would be backed up.
        backup_directory: PathBuf,
    },
    /// The destination is a directory and would be backed up before replacement.
    ReplaceDirectory {
        /// The directory where the existing directory would be backed up.
        backup_directory: PathBuf,
    },
    /// The destination is a symlink and would be backed up before replacement.
    ReplaceSymlink {
        /// The directory where the existing symlink would be backed up.
        backup_directory: PathBuf,
        /// The resolved target of the existing symlink.
        target: PathBuf,
    },
    /// The destination exists but cannot be replaced by this tool.
    Blocked {
        /// A human-readable reason the link cannot be applied.
        reason: String,
    },
}

impl LinkPreview {
    /// Fail when this link cannot be applied under the current credentials.
    pub fn ensure_applicable(&self) -> Result<()> {
        match &self.state {
            LinkPreviewState::MissingSource => bail!(
                "source missing: {} (needed for {})",
                self.source.printable(),
                self.destination.printable()
            ),
            LinkPreviewState::Blocked { reason } => {
                bail!("{}: {}", self.destination.printable(), reason)
            }
            _ => Ok(()),
        }
    }
}

/// Parsed dot-conf configuration ready to apply.
#[derive(Debug)]
pub struct DotConf {
    config_file: Option<PathBuf>,
    backup_directory: PathBuf,
    symlinks: BTreeMap<PathBuf, LinkConfig>,
    sys_symlinks: BTreeMap<PathBuf, LinkConfig>,
}

#[derive(Debug)]
struct LinkConfig {
    destinations: Vec<PathBuf>,
    hosts: Vec<String>,
}

impl DotConf {
    /// Validate structural conflicts between selected links in all configurations.
    ///
    /// Use [`Self::plan`] to inspect individual filesystem blockers as well.
    pub fn validate_configs(configs: &[&Self], scope: Scope) -> Result<()> {
        Self::plan(configs, scope).map(|_| ())
    }

    /// Inspect selected links without changing files.
    ///
    /// Structural conflicts fail the whole plan. Filesystem blockers are returned
    /// per link so a dry run can report all of them.
    pub fn preview(&self, scope: Scope) -> Result<Vec<LinkPreview>> {
        Ok(Self::plan(&[self], scope)?
            .links
            .into_iter()
            .map(|item| item.preview)
            .collect())
    }

    /// Apply selected links after checking the entire scope for blockers.
    ///
    /// Existing destinations are backed up before replacement. Runtime failures
    /// can leave earlier links applied. Application is not a transaction.
    pub fn apply(&self, scope: Scope) -> Result<()> {
        Self::apply_configs(&[self], scope)
    }
}
