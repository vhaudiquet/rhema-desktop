#!/usr/bin/env bash
# Packages an already built rhema-desktop binary into a macOS disk image:
# Rhema Desktop.app in a compressed DMG with an Applications shortcut
# for drag-to-install. Runs on macOS, where hdiutil builds the image.
#
#   .gitea/scripts/package-macos-dmg.sh
#   .gitea/scripts/package-macos-dmg.sh --binary target/release/rhema-desktop
#
# The app bundle carries Info.plist, assets/app-icon.icns and the
# license. codesign signs the bundle ad hoc unless CODESIGN_IDENTITY or
# --identity names a Developer ID identity.
set -euo pipefail

repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"

usage() {
  cat <<'USAGE'
package-macos-dmg: build the Rhema Desktop .app bundle and DMG.

  --binary PATH     the built rhema-desktop binary (default:
                    target/release/rhema-desktop)
  --version X.Y.Z   the app version (default: Cargo.toml)
  --output PATH     the DMG (default:
                    dist/rhema-desktop-darwin-<arch>.dmg)
  --identity NAME   codesign identity (default: CODESIGN_IDENTITY or
                    ad hoc "-")
  -h, --help        this text
USAGE
}

version="$(awk -F'"' '/^version =/{print $2; exit}' "$repo/Cargo.toml")"
binary="$repo/target/release/rhema-desktop"
output=
identity="${CODESIGN_IDENTITY:--}"

while [ $# -gt 0 ]; do
  case $1 in
    --binary) binary=${2:-}; shift 2 ;;
    --version) version=${2:-}; shift 2 ;;
    --output) output=${2:-}; shift 2 ;;
    --identity) identity=${2:-}; shift 2 ;;
    -h|--help) usage; exit 0 ;;
    *) echo "package-macos-dmg: unknown argument: $1 (see --help)" >&2; exit 1 ;;
  esac
done

[ -f "$binary" ] || { echo "package-macos-dmg: $binary does not exist" >&2; exit 1; }
command -v hdiutil >/dev/null 2>&1 ||
  { echo "package-macos-dmg: hdiutil is required; build the DMG on macOS" >&2; exit 1; }

case "$version" in
  [0-9]*.[0-9]*.[0-9]*) ;;
  *) echo "package-macos-dmg: version '$version' is not versioned" >&2; exit 1 ;;
esac

bundle_type="$(file -b "$binary")"
case "$bundle_type" in
  *Mach-O*) ;;
  *) echo "package-macos-dmg: $binary is not a Mach-O binary" >&2; exit 1 ;;
esac

arch="$(
  if command -v lipo >/dev/null 2>&1; then
    lipo -archs "$binary" 2>/dev/null || true
  else
    printf '%s\n' "$bundle_type"
  fi
)"
case "$arch" in
  *arm64*x86_64*|*x86_64*arm64*) platform=darwin-universal ;;
  *arm64*|*aarch64*) platform=darwin-arm64 ;;
  *x86_64*) platform=darwin-amd64 ;;
  *) echo "package-macos-dmg: cannot determine the architecture of $binary" >&2; exit 1 ;;
esac

if [ -z "$output" ]; then
  output="$repo/dist/rhema-desktop-$platform.dmg"
fi
mkdir -p "$(dirname "$output")"
binary="$(cd "$(dirname "$binary")" && pwd)/$(basename "$binary")"
output="$(cd "$(dirname "$output")" && pwd)/$(basename "$output")"

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

app="$tmp/Rhema Desktop.app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp "$binary" "$app/Contents/MacOS/rhema-desktop"
chmod 0755 "$app/Contents/MacOS/rhema-desktop"
cp "$repo/assets/app-icon.icns" "$app/Contents/Resources/AppIcon.icns"
cp "$repo/LICENSE" "$app/Contents/Resources/LICENSE"
sed "s/@VERSION@/$version/g" "$repo/packaging/macos/Info.plist" > "$app/Contents/Info.plist"
printf 'APPL????' > "$app/Contents/PkgInfo"

if command -v codesign >/dev/null 2>&1; then
  codesign --force --deep --sign "$identity" "$app"
else
  echo "package-macos-dmg: codesign not found; leaving the bundle unsigned" >&2
fi

stage="$tmp/stage"
mkdir -p "$stage"
mv "$app" "$stage/Rhema Desktop.app"
ln -s /Applications "$stage/Applications"

hdiutil create -volname "Rhema Desktop" -srcfolder "$stage" -ov -format UDZO "$output"
hdiutil verify "$output"

echo "packaged $output"
if command -v shasum >/dev/null 2>&1; then
  shasum -a 256 "$output"
fi
