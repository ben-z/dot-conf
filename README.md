# dot-conf

Manage dotfiles with one YAML file. `dot-conf` creates symlinks, backs up anything they replace, and leaves correct links alone. Preview changes before applying them, or check a machine for drift without writing files.

[Install](#install) · [Quick start](#quick-start) · [Configuration](#configuration) · [Commands](#commands) · [Recovery](#backups-and-recovery) · [Development](#development)

## Quick start

These commands use the current source. If your installed version lacks `--init` or `--check`, [install with Cargo](#cargo). From the directory that holds your dotfiles, create a starter config.

```sh
dot-conf --init
```

This creates `dot-conf.yaml` with commented examples and no active links. It never overwrites an existing file. Use `--init work.yaml` for a different name.

If your repository contains a file named `.vimrc`, edit the YAML to enable one link.

```yaml
backup_directory: ~/.local/state/dot-conf/backups
symlinks:
  .vimrc: ~/.vimrc
```

The **left** side is the source in your repository. The **right** side is where the symlink will go. Run a preview first.

```sh
dot-conf -n dot-conf.yaml
```

For example, if you keep your repository at `~/dotfiles` and already have a regular `~/.vimrc`, the preview looks like this.

```text
Dry run: no files will be changed.

dot-conf.yaml:
  [user] replace file ~/.vimrc -> ~/dotfiles/.vimrc
    backup directory: ~/.local/state/dot-conf/backups

Summary: 1 to back up and replace
```

The arrow points from the proposed link to its target. Once the plan looks right, apply it and check the result.

```sh
dot-conf -v dot-conf.yaml
dot-conf --check dot-conf.yaml
```

`-v` prints the exact backup path on stderr. Normal runs stay quiet on success. Running the same config again creates no additional backups for correct links.

## Install

### Linux and macOS

```sh
curl -fsSL https://raw.githubusercontent.com/ben-z/dot-conf/master/scripts/install.sh | bash
```

The installer selects the x86_64 or ARM64 release, verifies the archive against its SHA-256 checksum, and installs to `~/.local/bin/dot-conf`. If that directory is missing from `PATH`, the installer prints a command for the current shell. To choose a different directory, set `DOT_CONF_INSTALL_DIR` for the Bash process.

```sh
curl -fsSL https://raw.githubusercontent.com/ben-z/dot-conf/master/scripts/install.sh | DOT_CONF_INSTALL_DIR="$HOME/bin" bash
```

### Manual install, including Windows

Download the archive and matching `.sha256` file from [GitHub Releases](https://github.com/ben-z/dot-conf/releases/latest).

| Platform | Archive |
| --- | --- |
| Linux x86_64 | `dot-conf-x86_64-unknown-linux-musl.tar.gz` |
| Linux ARM64 | `dot-conf-aarch64-unknown-linux-musl.tar.gz` |
| macOS Intel | `dot-conf-x86_64-apple-darwin.tar.gz` |
| macOS Apple silicon | `dot-conf-aarch64-apple-darwin.tar.gz` |
| Windows x86_64 | `dot-conf-x86_64-pc-windows-msvc.zip` |

Compare the archive's SHA-256 digest with the downloaded checksum. Use `sha256sum`, `shasum -a 256`, or PowerShell's `Get-FileHash -Algorithm SHA256`. Extract the binary into a directory on `PATH` and run `dot-conf --version`. Linux archives use static musl builds. Windows needs permission to create symlinks, typically available with Developer Mode.

### Cargo

```sh
cargo install --locked --git https://github.com/ben-z/dot-conf
```

To install the current checkout, run `cargo install --locked --path .` at the repository root. Use `dot-conf --help` to see the options available in your installed version.

## Configuration

`backup_directory` is a required path. Both link sections are optional. Each source accepts one destination, a list of destinations, or a mapping with `destination`/`destinations` and an optional `host`/`hosts` filter. Quote names that YAML would interpret as numbers, booleans, or null. Custom tags such as `!include` are unsupported.

```yaml
backup_directory: ~/.local/state/dot-conf/backups
symlinks:
  .vimrc: ~/.vimrc
  nvim: ~/.config/nvim
  .tmux.conf:
    - ~/.tmux.conf
    - ~/.config/tmux/tmux.conf
  work.gitconfig:
    destination: ~/.gitconfig
    hosts: [work-laptop, workstation.example.org]
```

| Path | Base for relative paths |
| --- | --- |
| Source and `backup_directory` | Directory containing the real YAML file, following config symlinks |
| Destination | Directory where you run `dot-conf` |
| `~` or `~/...` | Home directory of the account running the command |

Use the complete link name, including for directories. For example, link `nvim` to `~/.config/nvim`. A trailing separator, `/.`, or `/..` cannot name a new link. Empty or blank paths and empty destination lists are errors. On Windows use long filenames without trailing dots or spaces. Reserved devices and alternate data streams are rejected. Single-quoted YAML strings preserve backslashes.

### Host filters

A short name like `work-laptop` matches both `work-laptop` and `work-laptop.example.org`. A fully qualified name only matches that full OS-reported hostname. Matching is case-insensitive. Use `hostname` to check the reported name and `dot-conf -nv dot-conf.yaml` to see skipped sources and their filters.

Omit the filter to apply on every host. Empty lists, nulls, blank hostnames, and whitespace in a hostname are errors. A skipped source can be absent from the machine.

### System links

`--scope user` processes `symlinks`. `--scope system` processes `sys_symlinks`. The default, `--scope all`, applies system links first across **all** input files. The tool runs with your current permissions and never invokes a privilege tool.

Use a separate config with absolute paths for privileged links. Only use trusted configs and sources that are protected against unauthorized changes.

```yaml
backup_directory: /var/backups/dot-conf
sys_symlinks:
  /opt/dotfiles/example.conf: /etc/example.conf
```

Preview with the same credentials you will use to apply the config. On systems with `sudo`, use the full path to a trusted executable if it is unavailable on the elevated account's `PATH`.

```sh
sudo dot-conf --scope system --dry-run /opt/dotfiles/system.yaml
sudo dot-conf --scope system /opt/dotfiles/system.yaml
```

## Commands

```text
dot-conf [OPTIONS] <CONFIG>...
dot-conf --init [FILE]
```

| Option | Result |
| --- | --- |
| `--init [FILE]` | Write a new starter file, defaulting to `dot-conf.yaml` |
| `-n`, `--dry-run` | Show the ordered plan, backup directories, blockers and totals without writing |
| `--check` | Report pending changes without writing, hiding unchanged rows unless verbose |
| `--json` | Produce a read-only JSON plan, equivalent to a dry run unless paired with `--check` |
| `--scope all\|user\|system` | Choose the sections to process |
| `--user-only`, `--sys-only` | Aliases for `--scope user` and `--scope system` |
| `-v`, `--verbose` | Include full paths in previews and link and backup details on apply. Use `-vv` for debug logs |
| `-q`, `--quiet` | Reduce logs and suppress normal `--check` text. Use `-qq` to disable logs |
| `-h`, `--help`, `-V`, `--version` | Show usage or the installed version |

Interactive previews abbreviate the home directory as `~` and wrap long links at the arrow. Piping output keeps full paths. Set `NO_COLOR=1` for plain text.

### Scripts and CI

```sh
dot-conf --check -q --scope user dot-conf.yaml work.yaml
dot-conf --check --json dot-conf.yaml work.yaml
```

| Exit code | Meaning |
| --- | --- |
| `0` | Success. For `--check`, every selected link is current or none were selected |
| `1` | A config error, missing source, blocked operation or runtime failure |
| `2` | Invalid command-line arguments |
| `3` | `--check` found changes and no blockers |

`--json` writes one object to stdout. It includes `mode`, `scope`, `hostname` (null if unused), `summary`, ordered `links`, and `skipped` sources. Summary counts are per destination. One missing source with two destinations counts as two affected links.

Each link includes its config, scope, source, destination and action. Actions are `create`, `unchanged`, `replace_file`, `replace_directory`, `replace_symlink`, `missing_source`, and `blocked`. Replacements include `backup_directory`, symlink replacements include the old `target`, and blockers include a `reason`. An error that prevents building the plan returns an object with an `error` field. Argument errors use stderr.

## Backups and recovery

Before writing anything, `dot-conf` checks all selected links in all inputs. It rejects duplicate source keys, overlapping or aliased destinations, directory cycles among configured links, and replacements that would move a protected path. Protected paths include active sources, backup directories, input configs, the home directory, and the working directory. macOS and Windows also check case and Unicode aliases conservatively, including on case-sensitive volumes.

Backups are created only for replacements. New backup directories are private on Unix. Names include a sanitized destination name, a UTC timestamp, a path hash and `.bak`. Very long names are shortened to make room for the suffix. Backups of relative symlinks use resolved targets. Directories need a backup location on the same filesystem. Regular files can be copied across filesystems.

To restore one destination manually, remove its mapping from the YAML, verify that the current destination is still the symlink you expect, and move that link aside. Move the corresponding backup from the `-v` output back to the original destination. Keep the source file in your repository intact. Backups of dotfiles begin with a dot, so use `ls -la` to see them.

A preview cannot reserve a path or guarantee free space, symlink permissions, or filesystem support. Replacements stage a new symlink first. If installing it fails, the tool attempts to restore that entry and reports the backup location if recovery fails. Earlier changes may remain after an interruption, concurrent edit or runtime error. Avoid simultaneous runs and use `--dry-run` again before retrying.

## Development

Rust 1.89 or newer is required. Run the same checks as CI from the repository root.

```sh
cargo fmt --all -- --check
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo test --locked --all-features
RUSTDOCFLAGS="-D warnings" cargo doc --locked --no-deps --all-features
cargo audit --deny warnings
bash -n scripts/install.sh
shellcheck scripts/install.sh
```

Install the RustSec checker with `cargo install cargo-audit --locked`. The tests use isolated directories and local installer fixtures. CI runs tests on Linux, macOS and Windows and checks the minimum Rust version. Installer tests run on Unix.

Pull requests and pushes to `master` build and extract all five release archives. Where the runner can execute the binary, CI creates a starter file, checks for drift, replaces an existing file and verifies the link and backup after a second run. Version tags such as `v0.1.1` also run CI and verify the checksums before publishing to GitHub Releases.

### How a run works

The [library](src/lib.rs) owns all filesystem decisions. The [CLI](src/main.rs) selects a mode and [formats the result](src/report.rs).

1. [Configuration](src/config.rs) turns all three YAML forms into the same set of sources and destinations. [Path handling](src/paths.rs) resolves their bases and identifies aliases.
2. [Planning](src/plan.rs) selects links by scope and host, then [inspects each destination](src/inspect.rs). [Validation](src/validate.rs) checks the combined plan for conflicts across inputs.
3. Preview, check and JSON stop here. [Apply](src/apply.rs) builds a fresh plan, stops on any blocker and rechecks each entry before writing. [Replacement and recovery](src/apply/backup.rs) operate on one entry at a time.

## License

GPL-3.0-only. See [LICENSE](LICENSE).
