#![deny(missing_docs)]
//! Apply dotfile symlink configurations described by YAML.

use crate::display::Printable;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};
use serde::de::value::{MapAccessDeserializer, SeqAccessDeserializer};
use serde::de::{self, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};

mod backup;
mod display;
mod plan;
pub use plan::{LinkPlan, PlannedLink, SkippedSource};

/// Which configured links to apply.
///
/// [`Scope::All`] applies system links first, so a system-link failure aborts
/// before user state is touched. That ordering is part of the failure behavior
/// covered by integration tests.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Scope {
    /// Apply system links, then user links.
    All,
    /// Apply user links only.
    User,
    /// Apply system links only.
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

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawConfig {
    backup_directory: RawPath,
    // Keep raw spellings distinct until normalize_links can diagnose aliases.
    // PathBuf equality would silently merge "dir/file" and "dir/./file".
    #[serde(default)]
    symlinks: BTreeMap<RawPath, RawLink>,
    #[serde(default)]
    sys_symlinks: BTreeMap<RawPath, RawLink>,
}

// Deserializing directly to String or PathBuf can coerce unquoted booleans
// and numbers. Require string scalars for source keys and backup paths alike.
#[derive(Debug, Eq, PartialEq, Ord, PartialOrd)]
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

#[derive(Debug, Deserialize)]
#[serde(untagged, expecting = "expected a string or a list of strings")]
enum OneOrMany<T> {
    One(T),
    Many(Vec<T>),
}

impl<T> OneOrMany<T> {
    fn into_vec(self) -> Vec<T> {
        match self {
            Self::One(value) => vec![value],
            Self::Many(values) => values,
        }
    }
}

#[derive(Debug)]
enum RawLink {
    Destinations(OneOrMany<PathBuf>),
    Options(RawLinkOptions),
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawLinkOptions {
    #[serde(alias = "destination")]
    destinations: OneOrMany<PathBuf>,
    #[serde(default, alias = "host", deserialize_with = "host_filter")]
    hosts: Vec<String>,
}

fn host_filter<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<String>, D::Error> {
    let hosts = OneOrMany::<String>::deserialize(deserializer)?.into_vec();
    if hosts.is_empty() {
        return Err(de::Error::custom(
            "empty host list. Omit hosts to apply on every machine",
        ));
    }
    Ok(hosts)
}

// Dispatch by YAML shape. An untagged enum here discards useful field errors
// such as a misspelled "destinations" or a duplicate "host".
impl<'de> Deserialize<'de> for RawLink {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct LinkVisitor;
        impl<'de> Visitor<'de> for LinkVisitor {
            type Value = RawLink;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a destination path, a list of paths, or a mapping with destinations and optional hosts")
            }

            fn visit_str<E: de::Error>(self, path: &str) -> Result<RawLink, E> {
                Ok(RawLink::Destinations(OneOrMany::One(path.into())))
            }

            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<RawLink, A::Error> {
                OneOrMany::deserialize(SeqAccessDeserializer::new(seq)).map(RawLink::Destinations)
            }

            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<RawLink, A::Error> {
                RawLinkOptions::deserialize(MapAccessDeserializer::new(map)).map(RawLink::Options)
            }
        }
        deserializer.deserialize_any(LinkVisitor)
    }
}

impl RawLink {
    fn into_parts(self) -> (OneOrMany<PathBuf>, Vec<String>) {
        match self {
            Self::Destinations(destinations) => (destinations, Vec::new()),
            Self::Options(options) => (options.destinations, options.hosts),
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
    /// Create a starter YAML file with no active links. Resolve the filename
    /// like [`Self::from_yaml_file`] and never overwrite an existing entry.
    pub fn write_starter(path: impl AsRef<Path>) -> Result<()> {
        let file = resolve_from_cwd(path.as_ref())?;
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

    /// Load a configuration from a YAML file.
    ///
    /// Relative source paths and `backup_directory` are resolved against the
    /// canonical directory containing the YAML file. Relative destinations are
    /// resolved against the process current working directory.
    pub fn from_yaml_file(path: impl AsRef<Path>) -> Result<Self> {
        let supplied_path = resolve_from_cwd(path.as_ref())?;
        let config_path = supplied_path
            .canonicalize()
            .with_context(|| format!("cannot open config file {}", supplied_path.printable()))?;
        if !fs::metadata(&config_path)?.is_file() {
            bail!(
                "expected a regular config file at {}",
                supplied_path.printable()
            );
        }
        let yaml = fs::read_to_string(&config_path)
            .with_context(|| format!("failed reading {}", config_path.printable()))?;
        let cwd = std::env::current_dir().context("failed reading current directory")?;

        let source_base = config_path
            .parent()
            .context("config file has no parent directory")?;
        let mut config = Self::from_yaml_str(&yaml, source_base, &cwd)
            .with_context(|| format!("in {}", config_path.printable()))?;
        config.config_file = Some(supplied_path);
        Ok(config)
    }

    /// Parse a configuration from YAML with explicit path bases.
    ///
    /// `source_base` is used for relative source paths and
    /// `backup_directory`. `destination_base` is used for relative
    /// destinations. Relative bases are made absolute at parse time. Pass
    /// absolute bases to avoid depending on the process working directory.
    pub fn from_yaml_str(yaml: &str, source_base: &Path, destination_base: &Path) -> Result<Self> {
        let options = serde_saphyr::options! { reject_unsupported_tags: true };
        let raw: RawConfig = serde_saphyr::from_str_with_options(yaml, options)
            .map_err(|err| anyhow!("failed parsing YAML\n{err}"))?;
        let backup_path = Path::new(&raw.backup_directory.0);
        let backup_directory = resolve_against(source_base, backup_path).with_context(|| {
            format!(
                "failed resolving backup_directory {}",
                backup_path.printable()
            )
        })?;
        let symlinks = normalize_links(source_base, destination_base, raw.symlinks)?;
        let sys_symlinks = normalize_links(source_base, destination_base, raw.sys_symlinks)?;
        validate_unique_destinations(&symlinks, &sys_symlinks)?;

        Ok(Self {
            config_file: None,
            backup_directory,
            symlinks,
            sys_symlinks,
        })
    }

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
            create_symlink(&preview.source, &preview.destination)?;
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

impl LinkPreview {
    /// Fail when this link cannot be applied under the current credentials.
    pub fn ensure_applicable(&self) -> Result<()> {
        match &self.state {
            LinkPreviewState::MissingSource => bail!("source missing: {}", self.source.printable()),
            LinkPreviewState::Blocked { reason } => {
                bail!("{}: {}", self.destination.printable(), reason)
            }
            _ => Ok(()),
        }
    }
}

fn normalize_links(
    source_base: &Path,
    destination_base: &Path,
    links: BTreeMap<RawPath, RawLink>,
) -> Result<BTreeMap<PathBuf, LinkConfig>> {
    let mut normalized = BTreeMap::new();
    for (RawPath(source), raw_link) in links {
        let source = Path::new(&source);
        let (destinations, hosts) = raw_link.into_parts();
        let resolved_source = resolve_against(source_base, source)
            .with_context(|| format!("failed resolving source {}", source.printable()))?;
        let resolved_destinations = destinations
            .into_vec()
            .into_iter()
            .map(|destination| {
                validate_destination_name(&destination)?;
                resolve_against(destination_base, &destination).with_context(|| {
                    format!("failed resolving destination {}", destination.printable())
                })
            })
            .collect::<Result<Vec<_>>>()?;
        if resolved_destinations.is_empty() {
            bail!("source {} has no destinations", source.printable());
        }
        if hosts.iter().any(|host| host.trim().is_empty()) {
            bail!("source {} has an empty hostname", source.printable());
        }
        if hosts
            .iter()
            .any(|host| host.contains(|c: char| c.is_whitespace() || c.is_control()))
        {
            bail!(
                "source {} has whitespace or a control character in a hostname",
                source.printable()
            );
        }
        if normalized
            .insert(
                resolved_source.clone(),
                LinkConfig {
                    destinations: resolved_destinations,
                    hosts,
                },
            )
            .is_some()
        {
            bail!(
                "source {} is configured more than once after path resolution",
                resolved_source.printable()
            );
        }
    }
    Ok(normalized)
}

fn validate_unique_destinations(
    symlinks: &BTreeMap<PathBuf, LinkConfig>,
    sys_symlinks: &BTreeMap<PathBuf, LinkConfig>,
) -> Result<()> {
    let mut seen = BTreeMap::new();
    for (scope, links) in [
        (LinkScope::User, symlinks),
        (LinkScope::System, sys_symlinks),
    ] {
        for (source, link) in links {
            for destination in &link.destinations {
                if let Some((previous_scope, previous_source)) =
                    seen.insert(destination.clone(), (scope, source.clone()))
                {
                    bail!(
                        "destination {} is configured more than once ({} source {} and {} source {})",
                        destination.printable(),
                        section_name(previous_scope),
                        previous_source.printable(),
                        section_name(scope),
                        source.printable()
                    );
                }
            }
        }
    }
    Ok(())
}

fn section_name(scope: LinkScope) -> &'static str {
    match scope {
        LinkScope::User => "symlinks",
        LinkScope::System => "sys_symlinks",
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

fn resolve_from_cwd(path: &Path) -> Result<PathBuf> {
    let cwd = std::env::current_dir().context("failed reading current directory")?;
    resolve_against(&cwd, path)
}

fn validate_destination_name(path: &Path) -> Result<()> {
    // Trailing separators and "." force the OS to follow an existing
    // directory symlink. They cannot name the new directory entry.
    let name = path.to_string_lossy();
    if !name.is_empty()
        && matches!(
            name.rsplit(std::path::is_separator).next(),
            Some("" | "." | "..")
        )
    {
        bail!(
            "destination {} must end in a link name (remove the trailing separator, . or ..)",
            path.printable()
        );
    }
    Ok(())
}

fn resolve_against(base: &Path, path: &Path) -> Result<PathBuf> {
    if path.as_os_str().to_string_lossy().trim().is_empty() {
        bail!("path must not be empty or blank");
    }
    if path.as_os_str().as_encoded_bytes().contains(&0) {
        bail!("path contains a null byte");
    }
    let expanded = expand_tilde(path)?;
    #[cfg(windows)]
    validate_windows_path(&expanded)?;
    let resolved = if expanded.is_absolute() {
        expanded
    } else {
        base.join(expanded)
    };
    // The OS interprets relative symlink targets from the destination's
    // parent, not from the base supplied to from_yaml_str.
    Ok(std::path::absolute(resolved)?)
}

#[cfg(windows)]
fn validate_windows_path(path: &Path) -> Result<()> {
    use std::path::{Component, Prefix};
    let mut components = path.components().peekable();
    while let Some(component) = components.next() {
        match component {
            Component::Prefix(prefix)
                if !path.has_root()
                    || matches!(prefix.kind(), Prefix::DeviceNS(_) | Prefix::Verbatim(_)) =>
            {
                bail!(
                    "use an absolute drive or network path: {}",
                    path.printable()
                )
            }
            Component::Normal(name) => {
                validate_windows_name(&name.to_string_lossy(), components.peek().is_none())
                    .with_context(|| format!("invalid path {}", path.printable()))?;
            }
            _ => {}
        }
    }
    Ok(())
}

#[cfg(any(windows, test))]
fn validate_windows_name(name: &str, final_component: bool) -> Result<()> {
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end_matches(' ');
    let short = stem.rsplit_once('~').is_some_and(|(_, suffix)| {
        !suffix.is_empty() && suffix.bytes().all(|byte| byte.is_ascii_digit())
    });
    // Existing parent aliases (including those in Windows' own TEMP path)
    // are resolved by path_identity. Never replace a short-name alias itself.
    if name.ends_with(['.', ' ']) || (final_component && short) {
        bail!("Windows paths must use long filenames without trailing dots or spaces");
    }
    let upper = stem.to_ascii_uppercase();
    let numbered_device = upper
        .strip_prefix("COM")
        .or_else(|| upper.strip_prefix("LPT"))
        .is_some_and(|suffix| {
            matches!(
                suffix,
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        });
    if numbered_device
        || matches!(
            upper.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        )
    {
        bail!("reserved Windows device name");
    }
    if name.contains(['<', '>', ':', '"', '|', '?', '*']) || name.chars().any(|ch| ch < ' ') {
        bail!("invalid Windows filename character");
    }
    Ok(())
}

fn expand_tilde(path: &Path) -> Result<PathBuf> {
    expand_tilde_with_home(path, home::home_dir().as_deref())
}

fn expand_tilde_with_home(path: &Path, home: Option<&Path>) -> Result<PathBuf> {
    let mut components = path.components();
    let Some(first) = components.next() else {
        bail!("path must not be empty");
    };
    if first.as_os_str() == "~" {
        let home = home
            .filter(|path| path.is_absolute())
            .context("cannot expand ~: current user's home directory is unavailable or relative")?;
        let suffix = components.as_path();
        return Ok(if suffix.as_os_str().is_empty() {
            home.to_owned()
        } else {
            home.join(suffix)
        });
    }
    if first.as_os_str().to_string_lossy().starts_with('~') {
        bail!(
            "unsupported home path {}; use ~ or ~/ for the current user",
            path.printable()
        );
    }
    Ok(path.to_path_buf())
}

// Resolve parent aliases without following the final symlink, which is the entry
// that will be replaced. Missing parents are resolved from their nearest ancestor.
fn path_identity(path: &Path) -> Result<PathBuf> {
    let absolute = std::path::absolute(path)?;
    match fs::symlink_metadata(&absolute) {
        Ok(metadata) if !metadata.file_type().is_symlink() => {
            return absolute
                .canonicalize()
                .with_context(|| format!("failed resolving {}", absolute.printable()));
        }
        Ok(_) => {}
        Err(err) if matches!(err.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {}
        Err(err) => {
            return Err(err).with_context(|| format!("failed inspecting {}", absolute.printable()))
        }
    }
    if absolute.file_name().is_none() {
        return absolute
            .canonicalize()
            .with_context(|| format!("failed resolving {}", absolute.printable()));
    }
    let mut ancestor = absolute.parent().context("path has no parent")?;
    let mut suffix = Vec::new();
    let mut resolved = loop {
        match ancestor.canonicalize() {
            Ok(parent) => break parent,
            Err(err) if matches!(err.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
                match fs::symlink_metadata(ancestor) {
                    Ok(_) => bail!("dangling parent symlink {}", ancestor.printable()),
                    Err(err)
                        if matches!(err.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
                    }
                    Err(err) => {
                        return Err(err)
                            .with_context(|| format!("failed inspecting {}", ancestor.printable()))
                    }
                }
                suffix.push(
                    ancestor
                        .file_name()
                        .with_context(|| format!("invalid parent {}", ancestor.printable()))?,
                );
                ancestor = ancestor.parent().context("path has no existing ancestor")?;
            }
            Err(err) => {
                return Err(err)
                    .with_context(|| format!("failed resolving parent {}", ancestor.printable()))
            }
        }
    };
    for component in suffix.into_iter().rev() {
        resolved.push(component);
    }
    if let Some(name) = absolute.file_name() {
        resolved.push(name);
    }
    Ok(resolved)
}

// macOS and Windows configs reject case/Unicode aliases conservatively, including
// absent destinations, so the first created link cannot hide the second mapping.
fn identity_key(path: PathBuf) -> PathBuf {
    #[cfg(any(target_os = "macos", windows))]
    {
        use caseless::Caseless;
        use unicode_normalization::UnicodeNormalization;
        PathBuf::from(
            path.to_string_lossy()
                .nfd()
                .default_case_fold()
                .nfd()
                .collect::<String>(),
        )
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        path
    }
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

fn inspect_destination(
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
    let euid = unsafe { libc::geteuid() };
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
        path_has_access(destination, libc::R_OK)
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
    parent_mode & sticky_bit() == 0 || euid == 0 || destination_uid == euid || parent_uid == euid
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn sticky_bit() -> u32 {
    libc::S_ISVTX
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))]
fn sticky_bit() -> u32 {
    libc::S_ISVTX as u32
}

#[cfg(unix)]
fn directory_is_writable(path: &Path, _: &fs::Metadata) -> Result<()> {
    path_has_access(path, libc::W_OK | libc::X_OK)
        .with_context(|| format!("{} is not writable or searchable", path.printable()))
}

#[cfg(not(unix))]
fn directory_is_writable(path: &Path, metadata: &fs::Metadata) -> Result<()> {
    if metadata.permissions().readonly() {
        bail!("{} is not writable", path.printable());
    }
    Ok(())
}

#[cfg(unix)]
fn path_has_access(path: &Path, mode: libc::c_int) -> Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let path = CString::new(path.as_os_str().as_bytes()).context("path contains a null byte")?;
    if unsafe { libc::access(path.as_ptr(), mode) } != 0 {
        return Err(std::io::Error::last_os_error().into());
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

fn symlink_backup_target(destination: &Path) -> Result<PathBuf> {
    let target = fs::read_link(destination)
        .with_context(|| format!("failed reading symlink {}", destination.printable()))?;
    if target.is_absolute() {
        return Ok(target);
    }

    Ok(destination
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(target))
}

fn create_symlink(source: &Path, destination: &Path) -> Result<()> {
    symlink::symlink_auto(source, destination).with_context(|| {
        format!(
            "failed to create symlink {} -> {}",
            destination.printable(),
            source.printable()
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn expand_tilde_preserves_non_utf8_suffix() {
        use std::ffi::OsString;
        use std::os::unix::ffi::{OsStrExt, OsStringExt};

        let path = PathBuf::from(OsString::from_vec(b"~/foo\xffbar".to_vec()));
        let expanded = expand_tilde_with_home(&path, Some(Path::new("/tmp/home"))).unwrap();

        assert_eq!(expanded.as_os_str().as_bytes(), b"/tmp/home/foo\xffbar");
    }

    #[cfg(unix)]
    #[test]
    fn sticky_directory_replacement_requires_entry_or_directory_owner() {
        let sticky_mode = sticky_bit() | 0o777;

        assert!(!sticky_directory_allows_replacement(
            sticky_mode,
            1000,
            1001,
            1002
        ));
        assert!(sticky_directory_allows_replacement(
            sticky_mode,
            1000,
            1001,
            1001
        ));
        assert!(sticky_directory_allows_replacement(
            sticky_mode,
            1000,
            1001,
            1000
        ));
        assert!(sticky_directory_allows_replacement(
            sticky_mode,
            1000,
            1001,
            0
        ));
        assert!(sticky_directory_allows_replacement(0o777, 1000, 1001, 1002));
    }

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

    #[test]
    fn windows_device_names_and_alternate_streams_are_not_link_names() {
        for name in [
            "nul",
            "CoN.txt",
            "aux .log",
            "COM1",
            "lpt².txt",
            "file:stream",
            "file?",
            "bad.",
            "dir ",
        ] {
            assert!(validate_windows_name(name, true).is_err(), "{name}");
            assert!(validate_windows_name(name, false).is_err(), "{name}");
        }
        for name in [
            ".gitconfig",
            "console",
            "compute",
            "COM10.txt",
            "含空格 的文件",
        ] {
            assert!(validate_windows_name(name, true).is_ok(), "{name}");
        }
        assert!(validate_windows_name("SHORT~1.ini", true).is_err());
        assert!(validate_windows_name("RUNNER~1", false).is_ok());
    }

    #[cfg(windows)]
    #[test]
    fn expand_tilde_accepts_windows_separator() {
        let expanded =
            expand_tilde_with_home(Path::new("~\\AppData"), Some(Path::new("C:\\Users\\ben")))
                .unwrap();

        assert_eq!(expanded, PathBuf::from("C:\\Users\\ben\\AppData"));
    }
}
