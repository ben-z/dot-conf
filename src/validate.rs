//! Conflicts between links, including aliases and directory cycles.
use crate::display::Printable;
use crate::paths::{identity_key, path_identity, symlink_backup_target};
use crate::{DotConf, LinkPlan, LinkPreviewState, PlannedLink};
use anyhow::{bail, Context, Result};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

type Destinations<'a> = BTreeMap<PathBuf, &'a PlannedLink>;

impl LinkPlan {
    pub(super) fn validate(&self, configs: &[&DotConf]) -> Result<()> {
        if self.links.is_empty() {
            return Ok(());
        }
        let mut destinations = Destinations::new();
        for item in &self.links {
            let destination = &item.preview.destination;
            let id = identity_key(path_identity(destination)?);
            if id.parent().is_none() {
                bail!("cannot replace filesystem root {}", destination.printable());
            }
            if let Some(previous) = destinations.insert(id, item) {
                let describe = |link: &PlannedLink| {
                    let config = configs[link.config_index]
                        .config_file
                        .as_ref()
                        .map(|file| format!(" in {}", file.printable()))
                        .unwrap_or_default();
                    format!("{}{config}", link.preview.source.printable())
                };
                bail!(
                    "destination {} is configured more than once ({} and {})",
                    destination.printable(),
                    describe(previous),
                    describe(item)
                );
            }
        }
        for (id, item) in &destinations {
            if let Some(parent) = id.ancestors().skip(1).find_map(|p| destinations.get(p)) {
                bail!(
                    "overlapping destinations: {} and {}",
                    parent.preview.destination.printable(),
                    item.preview.destination.printable()
                );
            }
        }

        // Look up the ancestors of each dependency in the destination index.
        // Comparing every destination with every dependency is quadratic.
        let mut checked = BTreeSet::new();
        let mut protect = |kind, path: &Path| -> Result<()> {
            if checked.insert(path.to_owned()) {
                for dependency in protected_paths(path)? {
                    check_dependency(&destinations, kind, path, &dependency)?;
                }
            }
            Ok(())
        };
        for config in configs {
            if let Some(file) = &config.config_file {
                protect("config file", file)?;
            }
        }
        if let Some(home) = std::env::home_dir().filter(|path| path.is_absolute()) {
            protect("home directory", &home)?;
        }
        protect("working directory", &std::env::current_dir()?)?;
        for item in &self.links {
            let link = &item.preview;
            protect(
                "backup directory",
                &configs[item.config_index].backup_directory,
            )?;
            protect("source", &link.source)?;
            protect(
                "destination parent",
                link.destination
                    .parent()
                    .context("destination has no parent")?,
            )?;
            if link.state == LinkPreviewState::Unchanged {
                // A currently correct link can resolve through a different
                // destination that this same plan intends to replace.
                let target = symlink_backup_target(&link.destination)?;
                for dependency in protected_paths(&target)? {
                    check_dependency(
                        &destinations,
                        "unchanged link",
                        &link.destination,
                        &dependency,
                    )?;
                }
            }
        }
        check_directory_cycles(&destinations)
    }
}

fn check_dependency(
    destinations: &Destinations<'_>,
    kind: &str,
    path: &Path,
    dependency: &Path,
) -> Result<()> {
    for ancestor in dependency.ancestors() {
        if let Some(item) = destinations.get(ancestor) {
            let original = &item.preview.destination;
            if kind == "source" && identity_key(path_identity(path)?) == ancestor {
                bail!(
                    "source and destination are the same path: {}",
                    original.printable()
                );
            }
            if kind == "unchanged link" && item.preview.state == LinkPreviewState::Unchanged {
                continue;
            }
            bail!(
                "destination {} would move or retarget {} {}",
                original.printable(),
                kind,
                path.printable()
            );
        }
    }
    Ok(())
}

// A link inside B pointing to A and one inside A pointing to B are unsafe
// together even though neither is recursive in isolation. Topologically remove
// sources with no incoming links. A non-empty remainder contains a cycle.
fn check_directory_cycles(destinations: &Destinations<'_>) -> Result<()> {
    let mut dirs = BTreeMap::new();
    let mut links = Vec::new();
    for (destination, item) in destinations {
        let link = &item.preview;
        if link.source.is_dir() && !matches!(link.state, LinkPreviewState::Blocked { .. }) {
            let source = identity_key(link.source.canonicalize()?);
            let index = dirs.len();
            let index = *dirs.entry(source).or_insert(index);
            links.push((destination, index));
        }
    }
    let mut incoming = vec![0; dirs.len()];
    let mut outgoing = vec![Vec::new(); dirs.len()];
    for (destination, source) in links {
        for parent in destination.ancestors().skip(1) {
            if let Some(&container) = dirs.get(parent) {
                outgoing[container].push(source);
                incoming[source] += 1;
            }
        }
    }
    let mut ready: Vec<_> = (0..dirs.len()).filter(|&i| incoming[i] == 0).collect();
    while let Some(i) = ready.pop() {
        for &next in &outgoing[i] {
            incoming[next] -= 1;
            if incoming[next] == 0 {
                ready.push(next);
            }
        }
    }
    if let Some((path, _)) = dirs.iter().find(|(_, &i)| incoming[i] > 0) {
        bail!(
            "directory cycle in configured links reachable through {}",
            path.printable()
        );
    }
    Ok(())
}

fn protected_paths(path: &Path) -> Result<BTreeSet<PathBuf>> {
    let mut pending = vec![std::path::absolute(path)?];
    let mut visited = BTreeSet::new();
    let mut protected = BTreeSet::new();
    while let Some(path) = pending.pop() {
        if !visited.insert(path_identity(&path)?) {
            continue;
        }
        for entry in path.ancestors() {
            protected.insert(identity_key(path_identity(entry)?));
            match fs::symlink_metadata(entry) {
                Ok(metadata) if metadata.file_type().is_symlink() => {
                    pending.push(symlink_backup_target(entry)?);
                }
                Ok(_) => {}
                Err(err)
                    if matches!(err.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {}
                Err(err) => {
                    return Err(err)
                        .with_context(|| format!("failed inspecting {}", entry.printable()))
                }
            }
        }
    }
    Ok(protected)
}
