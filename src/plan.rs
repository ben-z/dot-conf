//! Build one ordered plan for all inputs. No plan can be applied after the
//! fact: apply_configs always inspects the current filesystem.
use super::{
    identity_key, inspect_destination, link_applies_to_current_host, path_identity,
    protected_paths, symlink_backup_target, DotConf, LinkPreview, LinkPreviewState, LinkScope,
    Scope,
};
use crate::display::Printable;
use anyhow::{bail, Context, Result};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// The result of previewing one or more configurations together.
#[derive(Debug, Default)]
pub struct LinkPlan {
    /// Active links in application order, including blocked links.
    pub links: Vec<PlannedLink>,
    /// Sources excluded by host filters in the selected scope.
    pub skipped: Vec<SkippedSource>,
    /// The local hostname, only read if a host filter was evaluated.
    pub hostname: Option<String>,
}

/// An inspected link and the input it belongs to.
#[derive(Debug)]
pub struct PlannedLink {
    /// Zero-based index into the configurations supplied to [`DotConf::plan`].
    pub config_index: usize,
    /// The resolved paths, scope and intended change.
    pub preview: LinkPreview,
}

/// A configured source whose host filter did not match.
#[derive(Debug)]
pub struct SkippedSource {
    /// Zero-based index into the configurations supplied to [`DotConf::plan`].
    pub config_index: usize,
    /// The section that contains this source.
    pub scope: LinkScope,
    /// The resolved source path, which need not exist on this host.
    pub source: PathBuf,
    /// The destinations skipped for this source.
    pub destinations: Vec<PathBuf>,
    /// The hostnames configured for this source.
    pub hosts: Vec<String>,
}

impl DotConf {
    /// Preview all configurations together, checking for conflicts across files.
    /// System links precede user links. No directories or backups are created.
    pub fn plan(configs: &[&Self], scope: Scope) -> Result<LinkPlan> {
        let sections: &[LinkScope] = match scope {
            Scope::All => &[LinkScope::System, LinkScope::User],
            Scope::Sys => &[LinkScope::System],
            Scope::User => &[LinkScope::User],
        };
        let mut plan = LinkPlan::default();
        for &section in sections {
            for (config_index, config) in configs.iter().enumerate() {
                let sources = match section {
                    LinkScope::User => &config.symlinks,
                    LinkScope::System => &config.sys_symlinks,
                };
                for (source, link) in sources {
                    if !link_applies_to_current_host(link, &mut plan.hostname)? {
                        plan.skipped.push(SkippedSource {
                            config_index,
                            scope: section,
                            source: source.clone(),
                            destinations: link.destinations.clone(),
                            hosts: link.hosts.clone(),
                        });
                        continue;
                    }
                    for destination in &link.destinations {
                        let state =
                            inspect_destination(&config.backup_directory, source, destination)
                                .unwrap_or_else(|err| LinkPreviewState::Blocked {
                                    reason: format!("{err:#}"),
                                });
                        plan.links.push(PlannedLink {
                            config_index,
                            preview: LinkPreview {
                                scope: section,
                                source: source.clone(),
                                destination: destination.clone(),
                                state,
                            },
                        });
                    }
                }
            }
        }
        plan.validate(configs)?;
        log::debug!(
            "inspected {} link(s) in {} config(s) for {scope:?}",
            plan.links.len(),
            configs.len()
        );
        Ok(plan)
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
}

type Destinations<'a> = BTreeMap<PathBuf, &'a PlannedLink>;

impl LinkPlan {
    fn validate(&self, configs: &[&DotConf]) -> Result<()> {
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
        if let Some(home) = home::home_dir().filter(|path| path.is_absolute()) {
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
