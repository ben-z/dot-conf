//! Read-only terminal and JSON reports, both derived from the same plan.
use super::Cli;
use crate::display::Printable;
use anyhow::{Context, Result};
use clap::builder::styling::{AnsiColor, Style};
use dot_conf::{LinkPlan, LinkPreview, LinkPreviewState, LinkScope, Scope};
use serde::Serialize;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use unicode_width::UnicodeWidthStr;

#[derive(Default, Serialize)]
struct Summary {
    create: usize,
    replace: usize,
    unchanged: usize,
    missing: usize,
    blocked: usize,
    skipped: usize,
}

impl Summary {
    fn from_plan(plan: &LinkPlan) -> Self {
        let mut summary = Self {
            skipped: plan.skipped.iter().map(|s| s.destinations.len()).sum(),
            ..Self::default()
        };
        for item in &plan.links {
            match item.preview.state {
                LinkPreviewState::Create => summary.create += 1,
                LinkPreviewState::Unchanged => summary.unchanged += 1,
                LinkPreviewState::MissingSource => summary.missing += 1,
                LinkPreviewState::Blocked { .. } => summary.blocked += 1,
                LinkPreviewState::ReplaceFile { .. }
                | LinkPreviewState::ReplaceDirectory { .. }
                | LinkPreviewState::ReplaceSymlink { .. } => summary.replace += 1,
            }
        }
        summary
    }

    fn text(&self) -> String {
        let counts = [
            (self.create, "to create"),
            (self.replace, "to back up and replace"),
            (self.unchanged, "unchanged"),
            (
                self.missing,
                if self.missing == 1 {
                    "missing source"
                } else {
                    "missing sources"
                },
            ),
            (self.blocked, "blocked"),
            (self.skipped, "skipped by host"),
        ];
        let parts: Vec<_> = counts
            .into_iter()
            .filter(|(n, _)| *n > 0)
            .map(|(n, label)| format!("{n} {label}"))
            .collect();
        if parts.is_empty() {
            "No links selected".into()
        } else {
            parts.join(", ")
        }
    }
}

pub(super) fn show(cli: &Cli, plan: &LinkPlan) -> Result<ExitCode> {
    let summary = Summary::from_plan(plan);
    let failed = summary.missing + summary.blocked > 0;
    if cli.json {
        print_json(cli, plan, &summary)?;
    } else if !cli.check || cli.quiet == 0 {
        print_text(cli, plan, &summary)?;
    }
    if failed {
        if !cli.json {
            if cli.check && cli.quiet > 0 {
                for item in &plan.links {
                    if let Err(error) = item.preview.ensure_applicable() {
                        writeln!(
                            io::stderr().lock(),
                            "{}: {error:#}",
                            cli.filenames[item.config_index].printable()
                        )?;
                    }
                }
                return Ok(ExitCode::FAILURE);
            }
            let count = summary.missing + summary.blocked;
            let noun = if count == 1 { "link" } else { "links" };
            anyhow::bail!("{count} {noun} cannot be applied. No files changed.");
        }
        return Ok(ExitCode::FAILURE);
    }
    if cli.check && summary.create + summary.replace > 0 {
        return Ok(ExitCode::from(3));
    }
    Ok(ExitCode::SUCCESS)
}

fn print_text(cli: &Cli, plan: &LinkPlan, summary: &Summary) -> io::Result<()> {
    let mut output = anstream::stdout().lock();
    let layout = Layout::new(output.is_terminal(), cli.verbose > 0);
    let bold = Style::new().bold();
    let heading = if cli.check {
        "Check: no files will be changed."
    } else {
        "Dry run: no files will be changed."
    };
    writeln!(output, "{bold}{heading}{bold:#}")?;
    let mut previous = None;
    let mut seen = vec![false; cli.filenames.len()];
    for item in &plan.links {
        let index = item.config_index;
        seen[index] = true;
        if cli.check && cli.verbose == 0 && item.preview.state == LinkPreviewState::Unchanged {
            continue;
        }
        if previous != Some(index) {
            writeln!(
                output,
                "\n{bold}{}:{bold:#}",
                cli.filenames[index].printable()
            )?;
            previous = Some(index);
        }
        print_link(&mut output, &item.preview, &layout)?;
    }
    for skipped in &plan.skipped {
        seen[skipped.config_index] = true;
    }
    for (index, file) in cli.filenames.iter().enumerate() {
        if !seen[index] {
            writeln!(
                output,
                "\n{}: {}",
                file.printable(),
                match cli.resolved_scope() {
                    Scope::All => "no links in either section",
                    Scope::User => "no user links in symlinks",
                    Scope::Sys => "no system links in sys_symlinks",
                }
            )?;
        }
    }
    if !plan.skipped.is_empty() {
        writeln!(
            output,
            "\nHost filters skipped links on {}.",
            plan.hostname.as_deref().unwrap_or_default().printable()
        )?;
        if cli.verbose == 0 {
            writeln!(
                output,
                "  Use -v to see which sources and hosts were configured."
            )?;
        } else {
            for entry in &plan.skipped {
                writeln!(
                    output,
                    "  {}: {} (hosts: {})",
                    cli.filenames[entry.config_index].printable(),
                    entry.source.printable(),
                    entry.hosts.join(", ").printable()
                )?;
            }
        }
    }
    let totals = summary.text();
    if "Summary: ".len() + totals.width() > layout.width {
        writeln!(
            output,
            "\n{bold}Summary:{bold:#}\n  {}",
            totals.replace(", ", "\n  ")
        )?;
    } else {
        writeln!(output, "\n{bold}Summary:{bold:#} {totals}")?;
    }
    if summary.missing > 0 {
        writeln!(
            output,
            "Check missing paths relative to the YAML file, or limit those links with hosts."
        )?;
    }
    if summary.create + summary.replace == 0
        && summary.unchanged > 0
        && summary.missing + summary.blocked == 0
    {
        writeln!(output, "All selected links are up to date.")?;
    } else if cli.check
        && summary.create + summary.replace > 0
        && summary.missing + summary.blocked == 0
    {
        writeln!(
            output,
            "To apply these changes, run the same command without --check."
        )?;
    } else if plan.links.is_empty() && plan.skipped.is_empty() && cli.resolved_scope() == Scope::All
    {
        writeln!(
            output,
            "Add a source and destination under symlinks or sys_symlinks."
        )?;
    }
    output.flush()
}

// Adapt only the interactive report. Piped output always uses absolute paths
// and keeps each source/destination pair on one line.
struct Layout {
    width: usize,
    home: Option<PathBuf>,
}

impl Layout {
    fn new(terminal: bool, verbose: bool) -> Self {
        let width = if terminal {
            terminal_size::terminal_size()
                .filter(|(w, _)| w.0 > 0)
                .map_or(80, |(w, _)| usize::from(w.0))
        } else {
            usize::MAX
        };
        let home = if terminal && !verbose {
            std::env::home_dir().filter(|p| p.is_absolute() && p.parent().is_some())
        } else {
            None
        };
        Self { width, home }
    }

    fn detail(&self, output: &mut impl Write, label: &str, path: &Path) -> io::Result<()> {
        let path = self.path(path);
        let gap = if label.len() + 6 + path.width() > self.width {
            "\n      "
        } else {
            " "
        };
        writeln!(output, "    {label}:{gap}{path}")
    }

    fn path(&self, path: &Path) -> String {
        if let Some(suffix) = self
            .home
            .as_ref()
            .and_then(|home| path.strip_prefix(home).ok())
        {
            return Path::new("~").join(suffix).printable().into_owned();
        }
        path.printable().into_owned()
    }
}

fn print_link(output: &mut impl Write, link: &LinkPreview, layout: &Layout) -> io::Result<()> {
    let scope = match link.scope {
        LinkScope::User => "user",
        LinkScope::System => "system",
    };
    let (action, color) = match &link.state {
        LinkPreviewState::MissingSource => ("missing", AnsiColor::Red),
        LinkPreviewState::Blocked { .. } => ("blocked", AnsiColor::Red),
        LinkPreviewState::Create => ("create", AnsiColor::Green),
        LinkPreviewState::Unchanged => ("unchanged", AnsiColor::Cyan),
        LinkPreviewState::ReplaceFile { .. } => ("replace file", AnsiColor::Yellow),
        LinkPreviewState::ReplaceDirectory { .. } => ("replace directory", AnsiColor::Yellow),
        LinkPreviewState::ReplaceSymlink { .. } => ("replace symlink", AnsiColor::Yellow),
    };
    let style = color.on_default().bold();
    let destination = layout.path(&link.destination);
    let source = layout.path(&link.source);
    let heading_width = 2 + scope.len() + 3 + action.len();
    let first_line = heading_width + 1 + destination.width();
    write!(output, "  [{scope}] {style}{action}{style:#}")?;
    if first_line + 4 + source.width() <= layout.width {
        writeln!(output, " {destination} -> {source}")?;
    } else {
        let gap = if first_line > layout.width {
            "\n    "
        } else {
            " "
        };
        writeln!(output, "{gap}{destination}\n    -> {source}")?;
    }
    if let LinkPreviewState::ReplaceSymlink { target, .. } = &link.state {
        layout.detail(output, "existing target", target)?;
    }
    match &link.state {
        LinkPreviewState::ReplaceFile { backup_directory }
        | LinkPreviewState::ReplaceDirectory { backup_directory }
        | LinkPreviewState::ReplaceSymlink {
            backup_directory, ..
        } => {
            layout.detail(output, "backup directory", backup_directory)?;
        }
        LinkPreviewState::Blocked { reason } => writeln!(output, "    {reason}")?,
        LinkPreviewState::MissingSource => writeln!(output, "    source missing")?,
        _ => {}
    }
    Ok(())
}

fn scope_name(scope: Scope) -> &'static str {
    match scope {
        Scope::All => "all",
        Scope::User => "user",
        Scope::Sys => "system",
    }
}

fn print_json(cli: &Cli, plan: &LinkPlan, summary: &Summary) -> Result<()> {
    #[derive(Serialize)]
    struct Row<'a> {
        config: &'a Path,
        #[serde(flatten)]
        link: &'a LinkPreview,
    }
    #[derive(Serialize)]
    struct Skipped<'a> {
        config: &'a Path,
        scope: LinkScope,
        source: &'a Path,
        destinations: &'a [PathBuf],
        hosts: &'a [String],
    }
    #[derive(Serialize)]
    struct Report<'a> {
        mode: &'static str,
        scope: &'static str,
        hostname: Option<&'a str>,
        summary: &'a Summary,
        links: Vec<Row<'a>>,
        skipped: Vec<Skipped<'a>>,
    }

    let report = Report {
        mode: if cli.check { "check" } else { "dry_run" },
        scope: scope_name(cli.resolved_scope()),
        hostname: plan.hostname.as_deref(),
        summary,
        links: plan
            .links
            .iter()
            .map(|item| Row {
                config: &cli.filenames[item.config_index],
                link: &item.preview,
            })
            .collect(),
        skipped: plan
            .skipped
            .iter()
            .map(|s| Skipped {
                config: &cli.filenames[s.config_index],
                scope: s.scope,
                source: &s.source,
                destinations: &s.destinations,
                hosts: &s.hosts,
            })
            .collect(),
    };
    // Serialize before writing so a non-UTF-8 path cannot produce partial JSON.
    let json = serde_json::to_string(&report).context("cannot encode the plan as JSON")?;
    writeln!(io::stdout().lock(), "{json}")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn render(width: usize) -> String {
        let home = PathBuf::from("home");
        let preview = LinkPreview {
            scope: LinkScope::User,
            source: home.join("repository").join("配置"),
            destination: home.join(".vimrc"),
            state: LinkPreviewState::Create,
        };
        let mut bytes = Vec::new();
        print_link(
            &mut bytes,
            &preview,
            &Layout {
                home: Some(home),
                width,
            },
        )
        .unwrap();
        String::from_utf8(bytes).unwrap()
    }

    #[test]
    fn wraps_long_link_pairs_without_truncating_paths() {
        let narrow = render(32);
        assert_eq!(narrow.lines().count(), 2, "{narrow}");
        assert!(narrow.contains(".vimrc\n    -> ~"));
        assert!(narrow.contains("配置"));
        assert_eq!(render(80).lines().count(), 1);
        assert_eq!(render(16).lines().count(), 3);
    }
}
