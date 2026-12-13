//! Conflicts between links, including aliases and directory cycles.
use crate::display::Printable;
use crate::paths::{entry, entry_key, identity_key, symlink_target};
use crate::{DotConf, LinkPlan, LinkPreviewState, PlannedLink};
use anyhow::{bail, Context, Result};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

type Destinations<'a> = BTreeMap<PathBuf, &'a PlannedLink>;

impl LinkPlan {
    // Index the entries that would be replaced, not their symlink targets.
    fn destination_index(&self, configs: &[&DotConf]) -> Result<Destinations<'_>> {
        let mut destinations = Destinations::new();
        for item in &self.links {
            let destination = &item.preview.destination;
            // A broken parent can make a destination impossible to identify.
            // Keep the inspection error on that row. Any such row already
            // prevents the entire plan from executing.
            let id = match entry_key(destination) {
                Err(_) if item.preview.ensure_applicable().is_err() => continue,
                result => result?,
            };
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
        Ok(destinations)
    }

    pub(super) fn validate(&self, configs: &[&DotConf]) -> Result<()> {
        let mut destinations = self.destination_index(configs)?;
        if destinations.is_empty() {
            return Ok(());
        }
        let mut checked = BTreeSet::new();
        let mut protect = |path: &Path, purpose| -> Result<()> {
            if let Some(conflict) = first_conflict(path, &destinations, &mut checked)? {
                let original = &conflict.preview.destination;
                if conflict.preview.source == path && entry_key(path)? == entry_key(original)? {
                    bail!(
                        "source and destination are the same path: {}",
                        original.printable()
                    );
                }
                bail!(
                    "destination {} would move or retarget {purpose} {}",
                    original.printable(),
                    path.printable()
                );
            }
            Ok(())
        };
        for config in configs {
            if let Some(file) = &config.config_file {
                protect(file, "config file")?;
            }
        }
        if let Some(home) = std::env::home_dir().filter(|p| p.is_absolute()) {
            protect(&home, "home directory")?;
        }
        protect(&std::env::current_dir()?, "working directory")?;
        for item in &self.links {
            let link = &item.preview;
            if link.ensure_applicable().is_err() {
                continue;
            }
            protect(
                &configs[item.config_index].backup_directory,
                "backup directory",
            )?;
            protect(&link.source, "source")?;
            protect(
                link.destination
                    .parent()
                    .context("destination has no parent")?,
                "destination parent",
            )?;
        }
        check_directory_cycles(&destinations)?;

        // A correct link may resolve through other correct links, but none
        // of its dependencies can be replaced during this run.
        destinations.retain(|_, item| item.preview.state != LinkPreviewState::Unchanged);
        if destinations.is_empty() {
            return Ok(());
        }
        for item in &self.links {
            if item.preview.state == LinkPreviewState::Unchanged {
                let link = &item.preview.destination;
                let target = symlink_target(link)?;
                if let Some(conflict) = first_conflict(&target, &destinations, &mut checked)? {
                    bail!(
                        "destination {} would move or retarget unchanged link {}",
                        conflict.preview.destination.printable(),
                        link.printable()
                    );
                }
            }
        }
        Ok(())
    }
}

// Inspect each spelling of a parent once per plan. Read relative link targets
// from the real parent so cycles like "sub/../link" cannot grow indefinitely.
// Case folding is for comparisons only, never for a filesystem operation.
fn first_conflict<'a>(
    path: &Path,
    destinations: &Destinations<'a>,
    checked: &mut BTreeSet<PathBuf>,
) -> Result<Option<&'a PlannedLink>> {
    if checked.contains(path) {
        return Ok(None);
    }
    let mut pending = vec![path.to_owned()];
    while let Some(path) = pending.pop() {
        for component in path.components().as_path().ancestors() {
            if !checked.insert(component.to_owned()) {
                break;
            }
            let id = entry(component)?;
            if id.is_symlink {
                pending.push(symlink_target(&id.path)?);
            }
            if let Some(item) = identity_key(id.path)
                .ancestors()
                .find_map(|p| destinations.get(p))
            {
                return Ok(Some(item));
            }
        }
    }
    Ok(None)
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
