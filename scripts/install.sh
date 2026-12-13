#!/usr/bin/env bash
set -euo pipefail

REPO="ben-z/dot-conf"
BIN_NAME="dot-conf"

die() {
  printf 'dot-conf: %s\n' "$*" >&2
  exit 1
}

download() {
  curl --proto '=https' --proto-redir '=https' --retry 2 --connect-timeout 15 \
    -fsSL "$1" -o "$2" || die "Could not download ${1##*/} from $1"
}

cleanup() {
  rm -rf -- "${tmp_dir:?}"
  if [[ -n "$staged_binary" ]]; then
    rm -f -- "${staged_binary:?}"
  fi
}

install_dot_conf() {
  local tool os arch target install_dir destination archive url line pattern expected actual
  local -a checksum
  for tool in uname curl tar mktemp install mkdir mv rm; do
    command -v "$tool" >/dev/null || die "Required command not found: $tool"
  done
  if command -v sha256sum >/dev/null; then
    checksum=(sha256sum)
  elif command -v shasum >/dev/null; then
    checksum=(shasum -a 256)
  else
    die "Required command not found: sha256sum or shasum"
  fi

  os="$(uname -s)"
  arch="$(uname -m)"
  case "$os:$arch" in
    Linux:x86_64|Linux:amd64) target="x86_64-unknown-linux-musl" ;;
    Linux:aarch64|Linux:arm64) target="aarch64-unknown-linux-musl" ;;
    Darwin:x86_64|Darwin:amd64) target="x86_64-apple-darwin" ;;
    Darwin:arm64|Darwin:aarch64) target="aarch64-apple-darwin" ;;
    *) die "Unsupported OS/architecture: $os/$arch" ;;
  esac

  if [[ -n "${DOT_CONF_INSTALL_DIR:-}" ]]; then
    install_dir="$DOT_CONF_INSTALL_DIR"
    if [[ "$install_dir" != /* ]]; then
      install_dir="$PWD/$install_dir"
    fi
  elif [[ "${HOME:-}" == /* ]]; then
    install_dir="$HOME/.local/bin"
  else
    die "Set HOME or DOT_CONF_INSTALL_DIR to an install directory."
  fi
  destination="$install_dir/$BIN_NAME"
  if [[ -d "$destination" ]]; then
    die "Install destination is a directory: $destination"
  fi
  if [[ -e "$destination" && ! -f "$destination" && ! -L "$destination" ]]; then
    die "Install destination is not a regular file: $destination"
  fi

  tmp_dir="$(mktemp -d)"
  staged_binary=""
  trap cleanup EXIT
  archive="$BIN_NAME-$target.tar.gz"
  url="https://github.com/$REPO/releases/latest/download/$archive"
  download "$url" "$tmp_dir/$archive"
  download "$url.sha256" "$tmp_dir/$archive.sha256"

  # Never let a checksum file select which file(s) the verifier reads.
  line="$(<"$tmp_dir/$archive.sha256")"
  line="${line%$'\r'}"
  pattern='^([[:xdigit:]]{64}) [ *]([^[:space:]]+)$'
  if [[ ! "$line" =~ $pattern ]] || [[ "${BASH_REMATCH[2]}" != "$archive" ]]; then
    die "Expected a single SHA-256 checksum for $archive."
  fi
  # BSD and GNU sha256sum have different verification options. Both can
  # hash stdin, so the verifier never has to parse the downloaded manifest.
  expected="${BASH_REMATCH[1]}"
  actual="$("${checksum[@]}" < "$tmp_dir/$archive")" || die "Could not hash $archive."
  (shopt -s nocasematch && [[ "${actual%% *}" == "$expected" ]]) ||
    die "SHA-256 checksum failed for $archive. The installed binary was left untouched."

  tar -xzf "$tmp_dir/$archive" -C "$tmp_dir" "$BIN_NAME" || die "Cannot extract $BIN_NAME from $archive."
  if [[ ! -f "$tmp_dir/$BIN_NAME" || ! -x "$tmp_dir/$BIN_NAME" || -L "$tmp_dir/$BIN_NAME" ]]; then
    die "Archive must contain an executable file named $BIN_NAME"
  fi

  mkdir -p "$install_dir"
  staged_binary="$(mktemp "$install_dir/.dot-conf.XXXXXXXX")"
  install -m 0755 "$tmp_dir/$BIN_NAME" "$staged_binary"
  mv -f -- "$staged_binary" "$destination"
  staged_binary=""

  printf 'Installed %s\n' "$destination"
  if [[ ":${PATH:-}:" != *":$install_dir:"* ]]; then
    printf "Add it to PATH for this shell with\n  export PATH=%q:\"\$PATH\"\n" "$install_dir"
  fi
  printf 'Check the installation with dot-conf --version\n'
}

install_dot_conf
