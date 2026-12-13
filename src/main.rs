use crate::display::Printable;
use anyhow::Result;
use clap::{ArgAction, Parser, ValueEnum};
use dot_conf::{DotConf, Scope};
use log::LevelFilter;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

mod display;
mod report;

const EXAMPLES: &str = "\
Examples:
  dot-conf --init                   Start a dot-conf.yaml in this directory
  dot-conf -n dot-conf.yaml         Inspect links and backups without writing
  dot-conf -v dot-conf.yaml         Apply and report each link and backup
  dot-conf --check --scope user dot-conf.yaml work.yaml

Source and backup paths are relative to the YAML file. Relative destinations
start in the current directory. System links run first with your permissions.";

#[derive(Parser, Debug)]
#[command(
    name = "dot-conf",
    version,
    about = "Link dotfiles from YAML and back up anything they replace.",
    after_help = EXAMPLES,
    override_usage = "dot-conf [OPTIONS] <CONFIG>...\n       dot-conf --init [FILE]",
    arg_required_else_help = true
)]
struct Cli {
    #[arg(
        value_name = "CONFIG",
        required_unless_present = "init",
        help = "One or more YAML files to check together before applying"
    )]
    filenames: Vec<PathBuf>,

    #[arg(
        long,
        value_name = "FILE",
        num_args = 0..=1,
        default_missing_value = "dot-conf.yaml",
        conflicts_with_all = ["filenames", "dry_run", "check", "json", "scope", "user_only", "sys_only"],
        help = "Create a starter config without overwriting an existing file"
    )]
    init: Option<PathBuf>,

    #[arg(
        short = 'n',
        long,
        help = "Preview changes and blockers without writing files"
    )]
    dry_run: bool,

    #[arg(
        long,
        conflicts_with = "dry_run",
        help = "Check without writing (exit 0 if current, 3 if changes are needed, 1 on error)"
    )]
    check: bool,

    #[arg(
        long,
        help = "Print a read-only JSON plan (implies --dry-run unless used with --check)"
    )]
    json: bool,

    #[arg(
        long,
        value_enum,
        default_value = "all",
        help = "Select which links to process"
    )]
    scope: CliScope,

    #[arg(
        long,
        alias = "system-only",
        conflicts_with_all = ["scope", "user_only"],
        help = "Only process sys_symlinks (alias for --scope system)"
    )]
    sys_only: bool,

    #[arg(
        long,
        conflicts_with_all = ["scope", "sys_only"],
        help = "Only process symlinks (alias for --scope user)"
    )]
    user_only: bool,

    #[arg(short, long, action = ArgAction::Count, conflicts_with = "quiet",
          help = "Show link, backup and host details (-vv for debug logs)")]
    verbose: u8,

    #[arg(short, long, action = ArgAction::Count, conflicts_with = "verbose",
          help = "Reduce logging and hide --check text (-qq disables logs)")]
    quiet: u8,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, ValueEnum)]
enum CliScope {
    All,
    User,
    System,
}

impl Cli {
    fn resolved_scope(&self) -> Scope {
        match self.scope {
            _ if self.sys_only => Scope::Sys,
            _ if self.user_only => Scope::User,
            CliScope::All => Scope::All,
            CliScope::User => Scope::User,
            CliScope::System => Scope::Sys,
        }
    }

    fn log_level_filter(&self) -> LevelFilter {
        match self.quiet {
            0 => match self.verbose {
                0 => LevelFilter::Warn,
                1 => LevelFilter::Info,
                2 => LevelFilter::Debug,
                _ => LevelFilter::Trace,
            },
            1 => LevelFilter::Error,
            _ => LevelFilter::Off,
        }
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    init_logger(&cli);
    match run(&cli) {
        Ok(code) => code,
        Err(error) => {
            let message = format!("{error:#}");
            if cli.json {
                let json = serde_json::json!({ "error": message });
                if writeln!(io::stdout().lock(), "{json}").is_ok() {
                    return ExitCode::FAILURE;
                }
            }
            let mut stderr = anstream::stderr().lock();
            let _ = write!(stderr, "error: ");
            for line in message.lines() {
                let _ = writeln!(stderr, "{}", line.printable());
            }
            ExitCode::FAILURE
        }
    }
}

fn run(cli: &Cli) -> Result<ExitCode> {
    if let Some(file) = &cli.init {
        DotConf::write_starter(file)?;
        if cli.quiet == 0 {
            writeln!(
                io::stderr().lock(),
                "Created {}. Uncomment the links you need, then preview them with\n  dot-conf --dry-run {}",
                file.printable(),
                config_argument(file)
            )?;
        }
        return Ok(ExitCode::SUCCESS);
    }
    let mut configs = Vec::new();
    let mut errors = Vec::new();
    for path in &cli.filenames {
        match DotConf::from_yaml_file(path) {
            Ok(config) => configs.push(config),
            Err(error) => {
                let mut message = format!("{error:#}");
                if error
                    .downcast_ref::<io::Error>()
                    .is_some_and(|e| e.kind() == io::ErrorKind::NotFound)
                {
                    message.push_str("\nCheck the path or use --init to create a starter config.");
                }
                errors.push(message);
            }
        }
    }
    if !errors.is_empty() {
        anyhow::bail!("{}", errors.join("\n\n"));
    }
    let configs: Vec<_> = configs.iter().collect();
    let scope = cli.resolved_scope();
    if cli.dry_run || cli.check || cli.json {
        let plan = DotConf::plan(&configs, scope)?;
        return report::show(cli, &plan);
    }
    DotConf::apply_configs(&configs, scope)?;
    Ok(ExitCode::SUCCESS)
}

fn init_logger(cli: &Cli) {
    // Module-specific RUST_LOG filters take precedence over a global filter.
    // Build from scratch for explicit flags so even -qq is respected.
    let mut builder = if cli.verbose > 0 || cli.quiet > 0 {
        let mut builder = env_logger::Builder::new();
        builder.filter_level(cli.log_level_filter());
        builder
    } else {
        env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn"))
    };
    builder.format_timestamp(None).format_target(false).init();
}

// Make the suggested command usable with spaces, shell metacharacters
// and filenames beginning with a dash. Use PowerShell quoting on Windows.
fn config_argument(path: &Path) -> String {
    let name = path.printable();
    let prefix = if name.starts_with('-') { "-- " } else { "" };
    if name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"./_-".contains(&b))
    {
        return format!("{prefix}{name}");
    }
    let quote = if cfg!(windows) { "''" } else { "'\\''" };
    format!("{prefix}'{}'", name.replace('\'', quote))
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn rejects_sys_only_with_user_only() {
        let result = Cli::try_parse_from(["dot-conf", "--sys-only", "--user-only", "config.yaml"]);
        assert!(result.is_err());
    }

    #[test]
    fn resolves_scope_flag() {
        let cli = Cli::try_parse_from(["dot-conf", "--scope", "system", "config.yaml"]).unwrap();
        assert_eq!(cli.resolved_scope(), Scope::Sys);

        let cli = Cli::try_parse_from(["dot-conf", "--scope", "user", "config.yaml"]).unwrap();
        assert_eq!(cli.resolved_scope(), Scope::User);
    }

    #[test]
    fn rejects_scope_with_legacy_scope_flag() {
        let result = Cli::try_parse_from([
            "dot-conf",
            "--scope",
            "system",
            "--user-only",
            "config.yaml",
        ]);
        assert!(result.is_err());
    }

    #[test]
    fn help_includes_actionable_options() {
        let mut command = Cli::command();
        let help = command.render_long_help().to_string();

        assert!(help.contains("--scope <SCOPE>"));
        assert!(help.contains("--dry-run"));
        assert!(help.contains("--version"));
        assert!(help.contains("<CONFIG>..."));
    }
}
