//! Select links in application order and capture the filesystem state once.
use crate::inspect::inspect_destination;
use crate::{DotConf, LinkPreview, LinkPreviewState, LinkScope, Scope};
use anyhow::{anyhow, Context, Result};
use serde::Serialize;
use std::path::PathBuf;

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
#[derive(Debug, Serialize)]
pub struct SkippedSource {
    /// Zero-based index into the configurations supplied to [`DotConf::plan`].
    #[serde(skip)]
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
                plan.inspect_section(config, config_index, section)?;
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
}

impl LinkPlan {
    /// Each link that prevents application, with its input configuration index.
    /// Use this to report every actionable problem in application order.
    pub fn blockers(&self) -> impl Iterator<Item = (usize, anyhow::Error)> + '_ {
        self.links.iter().filter_map(|item| {
            item.preview
                .ensure_applicable()
                .err()
                .map(|error| (item.config_index, error))
        })
    }

    fn inspect_section(
        &mut self,
        config: &DotConf,
        config_index: usize,
        scope: LinkScope,
    ) -> Result<()> {
        let sources = match scope {
            LinkScope::User => &config.symlinks,
            LinkScope::System => &config.sys_symlinks,
        };
        for (source, link) in sources {
            if !self.matches_host(&link.hosts)? {
                self.skipped.push(SkippedSource {
                    config_index,
                    scope,
                    source: source.clone(),
                    destinations: link.destinations.clone(),
                    hosts: link.hosts.clone(),
                });
                continue;
            }
            for destination in &link.destinations {
                let state = inspect_destination(&config.backup_directory, source, destination)
                    .unwrap_or_else(|err| LinkPreviewState::Blocked {
                        reason: format!("{err:#}"),
                    });
                self.links.push(PlannedLink {
                    config_index,
                    preview: LinkPreview {
                        scope,
                        source: source.clone(),
                        destination: destination.clone(),
                        state,
                    },
                });
            }
        }
        Ok(())
    }

    fn matches_host(&mut self, hosts: &[String]) -> Result<bool> {
        if hosts.is_empty() {
            return Ok(true);
        }
        let hostname = match &self.hostname {
            Some(name) => name,
            None => self.hostname.insert(current_hostname()?),
        };
        Ok(host_matches(hosts, hostname))
    }
}

fn current_hostname() -> Result<String> {
    hostname::get()
        .context("failed reading hostname")?
        .into_string()
        .map_err(|hostname| {
            anyhow!(
                "hostname is not valid UTF-8: {}",
                hostname.to_string_lossy()
            )
        })
}

fn host_matches(hosts: &[String], current: &str) -> bool {
    let short = current.split_once('.').map_or(current, |(name, _)| name);
    hosts
        .iter()
        .any(|host| host.eq_ignore_ascii_case(current) || host.eq_ignore_ascii_case(short))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn only_short_filters_match_across_domains() {
        for (filter, current, expected) in [
            ("work", "work", true),
            ("WORK", "work.example.org", true),
            ("work.example.org", "WORK.example.org", true),
            ("work.example.org", "work", false),
            ("work.example.org", "work.other.org", false),
            ("work", "workstation.example.org", false),
        ] {
            assert_eq!(
                host_matches(&[filter.into()], current),
                expected,
                "{filter} against {current}"
            );
        }
    }

    #[test]
    fn preview_respects_host_filters() {
        let base = Path::new(".");
        let config = DotConf::from_yaml_str(
            "backup_directory: backups\nsymlinks:\n  missing: {destination: target, host: definitely-not-this-host.invalid}\n",
            base, base,
        ).unwrap();
        assert!(config.preview(Scope::User).unwrap().is_empty());
    }
}
