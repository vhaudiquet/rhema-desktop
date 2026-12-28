#!/usr/bin/env bash
# Packages an already built rhema-desktop.exe into the Windows setup
# executable. The NSIS script installs per user into
# %LOCALAPPDATA%\Programs\rhema, adds the directory to PATH, creates a
# Start Menu entry and an uninstaller, and runs the code channel
# installer when the rhema CLI is missing.
#
#   .gitea/scripts/package-windows-installer.sh
#   .gitea/scripts/package-windows-installer.sh --binary target/x86_64-pc-windows-gnu/release/rhema-desktop.exe
#
# Needs makensis (the nsis package on Debian/Ubuntu, brew install
# makensis on macOS, or the NSIS installer on Windows).
set -euo pipefail

repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"

usage() {
  cat <<'USAGE'
package-windows-installer: build the Rhema Desktop Windows setup executable.

  --binary PATH    the built rhema-desktop.exe (default: the host build or
                   the x86_64-pc-windows-gnu release build under target/)
  --version X.Y.Z  the app version (default: Cargo.toml)
  --output PATH    the setup executable (default:
                   dist/rhema-desktop-windows-amd64-setup.exe)
  --icon PATH      the installer icon (default: assets/app-icon.ico)
  -h, --help       this text
USAGE
}

version="$(awk -F'"' '/^version =/{print $2; exit}' "$repo/Cargo.toml")"
binary=
output="$repo/dist/rhema-desktop-windows-amd64-setup.exe"
icon="$repo/assets/app-icon.ico"

while [ $# -gt 0 ]; do
  case $1 in
    --binary) binary=${2:-}; shift 2 ;;
    --version) version=${2:-}; shift 2 ;;
    --output) output=${2:-}; shift 2 ;;
    --icon) icon=${2:-}; shift 2 ;;
    -h|--help) usage; exit 0 ;;
    *) echo "package-windows-installer: unknown argument: $1 (see --help)" >&2; exit 1 ;;
  esac
done

if [ -z "$binary" ]; then
  if [ -f "$repo/target/x86_64-pc-windows-gnu/release/rhema-desktop.exe" ]; then
    binary="$repo/target/x86_64-pc-windows-gnu/release/rhema-desktop.exe"
  else
    binary="$repo/target/release/rhema-desktop.exe"
  fi
fi

[ -f "$binary" ] || { echo "package-windows-installer: $binary does not exist" >&2; exit 1; }
[ -f "$icon" ] || { echo "package-windows-installer: $icon does not exist" >&2; exit 1; }
command -v makensis >/dev/null 2>&1 ||
  { echo "package-windows-installer: makensis is required (install nsis)" >&2; exit 1; }

case "$version" in
  [0-9]*.[0-9]*.[0-9]*) ;;
  *) echo "package-windows-installer: version '$version' is not X.Y.Z" >&2; exit 1 ;;
esac
version_quad="$(printf '%s' "$version" | sed 's/[^0-9.].*$//')"
case "$version_quad" in
  *.*.*.*) ;;
  *.*.*) version_quad="$version_quad.0" ;;
  *) version_quad="$version_quad.0.0" ;;
esac

mkdir -p "$(dirname "$output")"
binary="$(cd "$(dirname "$binary")" && pwd)/$(basename "$binary")"
output="$(mkdir -p "$(dirname "$output")" && cd "$(dirname "$output")" && pwd)/$(basename "$output")"
icon="$(cd "$(dirname "$icon")" && pwd)/$(basename "$icon")"

native_path() {
  if command -v cygpath >/dev/null 2>&1; then
    cygpath -w "$1"
  else
    printf '%s\n' "$1"
  fi
}

makensis -V2 -NOCD \
  -DVERSION="$version" \
  -DVERSIONQUAD="$version_quad" \
  -DBINARY="$(native_path "$binary")" \
  -DLICENSE="$(native_path "$repo/LICENSE")" \
  -DICON="$(native_path "$icon")" \
  -DOUTFILE="$(native_path "$output")" \
  "$(native_path "$repo/packaging/windows/rhema-desktop.nsi")"

echo "packaged $output"
if command -v sha256sum >/dev/null 2>&1; then
  sha256sum "$output"
elif command -v shasum >/dev/null 2>&1; then
  shasum -a 256 "$output"
fi
