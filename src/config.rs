//! Parse all three YAML link forms into one representation. Resolve each
//! path once, keeping raw source keys distinct until aliases can be diagnosed.

use crate::display::Printable;
use crate::paths::{resolve, validate_destination_name};
use crate::{DotConf, LinkConfig};
use anyhow::{anyhow, bail, Context, Result};
use serde::de::value::{MapAccessDeserializer, SeqAccessDeserializer};
use serde::de::{self, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawConfig {
    backup_directory: RawPath,
    #[serde(default)]
    symlinks: BTreeMap<RawPath, LinkConfig>,
    #[serde(default)]
    sys_symlinks: BTreeMap<RawPath, LinkConfig>,
}

impl DotConf {
    /// Read a regular file. Sources and backups start at the real file's
    /// directory. Relative destinations start at the working directory.
    pub fn from_yaml_file(path: impl AsRef<Path>) -> Result<Self> {
        let cwd = std::env::current_dir().context("failed reading current directory")?;
        let supplied = resolve(&cwd, path.as_ref(), "config file")?;
        let file = supplied
            .canonicalize()
            .with_context(|| format!("cannot open config file {}", supplied.printable()))?;
        if !file.is_file() {
            bail!("expected a regular config file at {}", supplied.printable());
        }
        let yaml = fs::read_to_string(&file)
            .with_context(|| format!("failed reading {}", file.printable()))?;
        let base = file
            .parent()
            .context("config file has no parent directory")?;
        let mut config = Self::from_yaml_str(&yaml, base, &cwd)
            .with_context(|| format!("in {}", file.printable()))?;
        // Protect the path the user typed as well as the file it points to.
        config.config_file = Some(supplied);
        Ok(config)
    }

    /// Parse YAML with explicit bases for sources (including backups) and
    /// destinations. Relative bases are made absolute at parse time.
    pub fn from_yaml_str(yaml: &str, source_base: &Path, destination_base: &Path) -> Result<Self> {
        let options = serde_saphyr::options! { reject_unsupported_tags: true };
        let raw: RawConfig = serde_saphyr::from_str_with_options(yaml, options)
            .map_err(|err| anyhow!("failed parsing YAML\n{err}"))?;
        let normalize = |links| normalize_links(links, source_base, destination_base);
        let config = Self {
            config_file: None,
            backup_directory: resolve(
                source_base,
                Path::new(&raw.backup_directory.0),
                "backup_directory",
            )?,
            symlinks: normalize(raw.symlinks)?,
            sys_symlinks: normalize(raw.sys_symlinks)?,
        };
        config.check_unique_destinations()?;
        Ok(config)
    }

    // Catch exact duplicates at parse time, even in a currently disabled
    // section. The planner checks filesystem aliases across active inputs.
    fn check_unique_destinations(&self) -> Result<()> {
        let mut seen = BTreeMap::new();
        for (section, links) in [
            ("symlinks", &self.symlinks),
            ("sys_symlinks", &self.sys_symlinks),
        ] {
            for (source, link) in links {
                for dest in &link.destinations {
                    if let Some((other, previous)) = seen.insert(dest, (section, source)) {
                        bail!(
                            "destination {} is configured more than once ({other} source {} and {section} source {})",
                            dest.printable(), previous.printable(), source.printable()
                        );
                    }
                }
            }
        }
        Ok(())
    }
}

fn normalize_links(
    links: BTreeMap<RawPath, LinkConfig>,
    source_base: &Path,
    destination_base: &Path,
) -> Result<BTreeMap<PathBuf, LinkConfig>> {
    let mut normalized = BTreeMap::new();
    for (RawPath(name), mut link) in links {
        let source = resolve(source_base, Path::new(&name), "source")?;
        if link.destinations.is_empty() {
            bail!("source {} has no destinations", name.printable());
        }
        for destination in &mut link.destinations {
            validate_destination_name(destination)?;
            *destination = resolve(destination_base, destination, "destination")?;
        }
        if normalized.insert(source, link).is_some() {
            bail!(
                "source {} is configured more than once after path resolution",
                name.printable()
            );
        }
    }
    Ok(normalized)
}

// String and PathBuf can coerce a bare boolean or number. Asking for the
// scalar's actual type also keeps "dir/file" distinct from "dir/./file".
#[derive(Eq, PartialEq, Ord, PartialOrd)]
struct RawPath(String);

impl<'de> Deserialize<'de> for RawPath {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct PathVisitor;
        impl Visitor<'_> for PathVisitor {
            type Value = RawPath;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a path string (quote names such as 'false' or '42')")
            }

            fn visit_str<E: de::Error>(self, path: &str) -> Result<RawPath, E> {
                Ok(RawPath(path.to_owned()))
            }
        }
        deserializer.deserialize_any(PathVisitor)
    }
}

fn one_or_many<'de, D: Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<Vec<T>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged, expecting = "a string or a list of strings")]
    enum Values<T> {
        One(T),
        Many(Vec<T>),
    }
    Ok(match Values::deserialize(d)? {
        Values::One(value) => vec![value],
        Values::Many(values) => values,
    })
}

fn host_filter<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    let hosts: Vec<String> = one_or_many(d)?;
    if hosts.is_empty() {
        return Err(de::Error::custom(
            "empty host list. Omit hosts to apply on every machine",
        ));
    }
    for host in &hosts {
        if host.trim().is_empty() {
            return Err(de::Error::custom("empty hostname"));
        }
        if host.contains(|c: char| c.is_whitespace() || c.is_control()) {
            return Err(de::Error::custom(
                "whitespace or control character in hostname",
            ));
        }
    }
    Ok(hosts)
}

// Choose the form by shape. Trying several alternatives for a mapping
// would discard diagnostics for misspelled and duplicate option names.
impl<'de> Deserialize<'de> for LinkConfig {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct LinkVisitor;
        impl<'de> Visitor<'de> for LinkVisitor {
            type Value = LinkConfig;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a destination path, a list of paths, or a mapping with destinations and optional hosts")
            }

            fn visit_str<E: de::Error>(self, path: &str) -> Result<LinkConfig, E> {
                Ok(LinkConfig {
                    destinations: vec![path.into()],
                    hosts: Vec::new(),
                })
            }

            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<LinkConfig, A::Error> {
                Ok(LinkConfig {
                    destinations: one_or_many(SeqAccessDeserializer::new(seq))?,
                    hosts: Vec::new(),
                })
            }

            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<LinkConfig, A::Error> {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Options {
                    #[serde(alias = "destination", deserialize_with = "one_or_many")]
                    destinations: Vec<PathBuf>,
                    #[serde(default, alias = "host", deserialize_with = "host_filter")]
                    hosts: Vec<String>,
                }
                let options = Options::deserialize(MapAccessDeserializer::new(map))?;
                Ok(LinkConfig {
                    destinations: options.destinations,
                    hosts: options.hosts,
                })
            }
        }
        d.deserialize_any(LinkVisitor)
    }
}
