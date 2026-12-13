//! Select links in application order and capture the filesystem state once.
use crate::inspect::inspect_destination;
use crate::{DotConf, LinkConfig, LinkPreview, LinkPreviewState, LinkScope, Scope};
use anyhow::{anyhow, Context, Result};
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

fn host_matches(hosts: &[String], current_host: &str) -> bool {
    let (current_short, _) = hostname_parts(current_host);

    hosts.iter().any(|host| {
        let (_, host_is_fqdn) = hostname_parts(host);
        if host_is_fqdn {
            host.eq_ignore_ascii_case(current_host)
        } else {
            host.eq_ignore_ascii_case(current_short)
        }
    })
}

fn hostname_parts(hostname: &str) -> (&str, bool) {
    hostname
        .split_once('.')
        .map_or((hostname, false), |(short, _)| (short, true))
}

fn link_applies_to_current_host(
    link: &LinkConfig,
    current_host: &mut Option<String>,
) -> Result<bool> {
    if link.hosts.is_empty() {
        return Ok(true);
    }
    if current_host.is_none() {
        *current_host = Some(current_hostname()?);
    }
    let hostname = current_host.as_deref().expect("hostname was initialized");
    Ok(host_matches(&link.hosts, hostname))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    #[test]
    fn host_matching_accepts_short_and_fully_qualified_forms() {
        assert!(host_matches(
            &[String::from("workstation")],
            "workstation.example.test"
        ));
        assert!(host_matches(
            &[String::from("workstation.example.test")],
            "workstation.example.test"
        ));
        assert!(host_matches(
            &[String::from("WORKSTATION")],
            "workstation.example.test"
        ));
        assert!(!host_matches(
            &[String::from("workstation.example.test")],
            "workstation"
        ));
        assert!(host_matches(&[String::from("workstation")], "workstation"));
        assert!(!host_matches(
            &[String::from("workstation.other.test")],
            "workstation.example.test"
        ));
    }

    #[test]
    fn preview_respects_host_filters() {
        let mut symlinks = BTreeMap::new();
        symlinks.insert(
            PathBuf::from("/definitely/missing/source"),
            LinkConfig {
                destinations: vec![PathBuf::from("/definitely/missing/destination")],
                hosts: vec![String::from("definitely-not-this-host.invalid")],
            },
        );
        let config = DotConf {
            config_file: None,
            backup_directory: PathBuf::from("/tmp/dot-conf-backups"),
            symlinks,
            sys_symlinks: BTreeMap::new(),
        };

        let previews = config.preview(Scope::User).unwrap();

        assert!(previews.is_empty());
    }
}
