#!/bin/sh
# Publishes one platform's rhema-desktop and rhema-broker artifacts to
# their distribution channels, for a host the release matrix cannot
# reach (a Mac, which builds darwin-arm64 or darwin-amd64 with the
# host toolchain, or a Windows machine with the MSVC/GNU toolchain).
#
#   .gitea/scripts/publish-binary.sh --version 0.1.0
#   .gitea/scripts/publish-binary.sh --version 0.1.0 --upload
#
# The channels are the desktop/ and broker/ prefixes of the get.rhema.rs
# bucket: a tarball under each channel's <version>/ directory, then a
# manifest rewrites from every tarball each prefix holds. The desktop
# tarball carries rhema-desktop and the license; the broker tarball
# carries rhema-broker and the license. A desktop never ships a broker
# beside itself: it runs the broker channel's installer on a remote host
# when that host has none installed.
#
# Run it after the tag's release job, so the manifests it rewrites are
# the ones that release wrote and stable sits where the release put it
# (--keep-stable). The credentials are the pair the release workflow
# uses; the rhema-dist chart's NOTES prints the kubectl line that reads
# them.
#
# The build comes from the tag: a temporary worktree at v<version> is
# created for it, so the caller's checkout stays as it was.
set -eu

BASE="${RHEMA_DIST_BASE:-https://get.rhema.rs}"
ENDPOINT="${RHEMA_DIST_S3_ENDPOINT:-https://s3.rhema.rs}"
BUCKET="${RHEMA_DIST_BUCKET:-get}"

say() { printf '%s\n' "$*"; }
die() { printf 'publish-binary: %s\n' "$*" >&2; exit 1; }

usage() {
  cat <<'USAGE'
publish-binary: build one platform's rhema-desktop and rhema-broker
artifacts and publish them.

  --repo PATH       the rhema-desktop checkout to build from (default: .)
  --version X.Y.Z   the channel version; must match that checkout
  --upload          upload the tarballs and rewrite the manifests
  -h, --help        this text

Builds with the host toolchain (native: no cross flags) from a
temporary worktree at the version's tag, leaving the caller's checkout
as it was. Packages rhema-desktop-<platform>.tar.gz with rhema-desktop,
LICENSE, and on Linux the desktop launcher and icons under share/, and
rhema-broker-<platform>.tar.gz with rhema-broker and LICENSE. On macOS
also builds rhema-desktop-<platform>.dmg; on Windows,
when makensis is installed, rhema-desktop-<platform>-setup.exe. With
--upload adds the desktop artifacts under desktop/<version>/, the broker
tarball under broker/<version>/, and rewrites both channel manifests from
every tarball each prefix holds, keeping each channel's stable pointer
where it was.
USAGE
}

platform() {
  case $1 in
    x86_64-unknown-linux-gnu) echo linux-amd64 ;;
    aarch64-unknown-linux-gnu) echo linux-arm64 ;;
    aarch64-apple-darwin) echo darwin-arm64 ;;
    x86_64-apple-darwin) echo darwin-amd64 ;;
    x86_64-pc-windows-gnu|x86_64-pc-windows-msvc) echo windows-amd64 ;;
    *) return 1 ;;
  esac
}

repo=.
version=
upload=no
while [ $# -gt 0 ]; do
  case $1 in
    --repo) repo=${2:-}; shift 2 ;;
    --version) version=${2:-}; shift 2 ;;
    --upload) upload=yes; shift ;;
    -h|--help) usage; exit 0 ;;
    *) die "unknown argument: $1 (see --help)" ;;
  esac
done

[ -n "$version" ] || die "--version is required"
[ -d "$repo" ] || die "$repo is not a directory"
repo="$(cd "$repo" && pwd)"
script_repo="$(cd "$(dirname "$0")/../.." && pwd)"
git -C "$repo" rev-parse --git-dir >/dev/null 2>&1 ||
  die "$repo is not a git checkout (point --repo at one)"

tag="v$version"
if ! git -C "$repo" rev-parse -q --verify "refs/tags/$tag" >/dev/null 2>&1; then
  say "no $tag in $repo; fetching tags ..."
  git -C "$repo" fetch --quiet --tags origin >/dev/null 2>&1 || true
fi

tmp=
worktree=
cleanup() {
  [ -z "${tmp:-}" ] || rm -rf "$tmp"
  if [ -n "${worktree:-}" ]; then
    git -C "$repo" worktree remove --force "$worktree" >/dev/null 2>&1 ||
      rm -rf "$worktree"
    rmdir "$(dirname "$worktree")" >/dev/null 2>&1 || true
  fi
}
trap cleanup EXIT

src="$repo"
if git -C "$repo" rev-parse -q --verify "refs/tags/$tag" >/dev/null 2>&1; then
  worktree="$(mktemp -d)/rhema-desktop-$tag"
  say "checking $tag out into a temporary worktree ..."
  git -C "$repo" worktree add --quiet --detach "$worktree" "$tag" ||
    die "cannot check $tag out"
  src="$worktree"
else
  say "warning: $repo carries no $tag tag; building the checkout as it is"
fi

[ -f "$src/Cargo.toml" ] || die "$src carries no Cargo.toml (point --repo at a rhema-desktop checkout)"
workspace_version="$(awk -F'"' '/^version =/{print $2; exit}' "$src/Cargo.toml")"
[ "$version" = "$workspace_version" ] ||
  die "the workspace carries version $workspace_version, not $version"
for manifest in "$src"/crates/*/Cargo.toml; do
  grep -q '^version\.workspace = true' "$manifest" ||
    die "${manifest#"$src"/} does not inherit the workspace version"
done

host="$(rustc -vV | sed -n 's/^host: //p')"
name="$(platform "$host")" || die "no channel name for host $host"
exe=
case $name in windows-*) exe=.exe ;; esac
desktop_bundle="rhema-desktop-$name"
broker_bundle="rhema-broker-$name"

# Share the checkout's target dir: dependencies, the expensive half of a
# release build, are reused across the worktree.
target_dir="${CARGO_TARGET_DIR:-$repo/target}"
case $target_dir in
  /*) ;;
  *) target_dir="$(pwd)/$target_dir" ;;
esac
say "building rhema-desktop $version for $host from $src ..."
(cd "$src" && CARGO_TARGET_DIR="$target_dir" cargo build --locked --release \
  -p rhema-desktop -p rhema-broker)

label="$("$target_dir/release/rhema-desktop$exe" --version 2>/dev/null | head -1)" || true
if [ "$label" != "rhema-desktop $version" ]; then
  if [ -n "$worktree" ]; then
    die "the built desktop reports '$label', not 'rhema-desktop $version'; refusing to publish a tree that is not the release"
  fi
  say "warning: the built desktop reports '$label'; the channel entry still says $version"
fi
broker_label="$("$target_dir/release/rhema-broker$exe" --version 2>/dev/null | head -1)" || true
case $broker_label in
  "rhema-broker $version "*) ;;
  *)
    if [ -n "$worktree" ]; then
      die "the built broker reports '$broker_label', not 'rhema-broker $version ...'; refusing to publish a tree that is not the release"
    fi
    say "warning: the built broker reports '$broker_label'; the channel entry still says $version"
    ;;
esac

# The packages land under target/, ignored by git and easy to inspect:
# a build without --upload leaves them there.
desktop_pkg="$target_dir/publish/desktop/$version"
broker_pkg="$target_dir/publish/broker/$version"
mkdir -p "$desktop_pkg" "$broker_pkg"
cp "$target_dir/release/rhema-desktop$exe" "$desktop_pkg/rhema-desktop$exe"
cp "$src/LICENSE" "$desktop_pkg/LICENSE"
desktop_files="rhema-desktop$exe LICENSE"
case "$name" in
  linux-*)
    if [ -d "$src/packaging/linux/share" ]; then
      cp -R "$src/packaging/linux/share" "$desktop_pkg/"
      desktop_files="$desktop_files share"
    fi
    ;;
esac
tar -czf "$desktop_pkg/$desktop_bundle.tar.gz" -C "$desktop_pkg" $desktop_files
cp "$target_dir/release/rhema-broker$exe" "$broker_pkg/rhema-broker$exe"
cp "$src/LICENSE" "$broker_pkg/LICENSE"
tar -czf "$broker_pkg/$broker_bundle.tar.gz" -C "$broker_pkg" "rhema-broker$exe" LICENSE
say "packaged $desktop_pkg/$desktop_bundle.tar.gz"
say "packaged $broker_pkg/$broker_bundle.tar.gz"

# The app bundle and setup executable wrap the same built binary as
# the tarball: a DMG on macOS, an NSIS setup executable on Windows.
extra=
case "$name" in
  darwin-*)
    bash "$script_repo/.gitea/scripts/package-macos-dmg.sh" \
      --binary "$target_dir/release/rhema-desktop" \
      --version "$version" \
      --output "$desktop_pkg/rhema-desktop-$name.dmg"
    extra="$desktop_pkg/rhema-desktop-$name.dmg"
    ;;
  windows-*)
    if command -v makensis >/dev/null 2>&1; then
      bash "$script_repo/.gitea/scripts/package-windows-installer.sh" \
        --binary "$target_dir/release/rhema-desktop$exe" \
        --version "$version" \
        --output "$desktop_pkg/rhema-desktop-$name-setup.exe"
      extra="$desktop_pkg/rhema-desktop-$name-setup.exe"
    else
      say "warning: makensis not found; skipped the Windows setup executable"
    fi
    ;;
esac

if [ "$upload" != yes ]; then
  say ""
  say "not uploaded; rerun with --upload once the credentials are exported"
  exit 0
fi

command -v aws >/dev/null 2>&1 || die "the aws CLI is required to upload (brew install awscli)"
[ -n "${AWS_ACCESS_KEY_ID:-}" ] || die "AWS_ACCESS_KEY_ID is not set"
[ -n "${AWS_SECRET_ACCESS_KEY:-}" ] || die "AWS_SECRET_ACCESS_KEY is not set"

aws s3 cp "$desktop_pkg/$desktop_bundle.tar.gz" "s3://$BUCKET/desktop/$version/" --endpoint-url "$ENDPOINT"
if [ -n "$extra" ]; then
  aws s3 cp "$extra" "s3://$BUCKET/desktop/$version/" --endpoint-url "$ENDPOINT"
fi
aws s3 cp "$broker_pkg/$broker_bundle.tar.gz" "s3://$BUCKET/broker/$version/" --endpoint-url "$ENDPOINT"

# The manifest script hashes every platform each channel's version
# prefix holds, as served, and keeps the stable pointers where the
# release left them.
bash "$script_repo/.gitea/scripts/publish-manifest.sh" "$version" --keep-stable

say ""
say "published $desktop_bundle at $BASE/desktop/$version/$desktop_bundle.tar.gz"
say "published $broker_bundle at $BASE/broker/$version/$broker_bundle.tar.gz"
say "install desktop: curl -fsSL $BASE/desktop.sh | sh"
say "install broker on a host: curl -fsSL $BASE/broker.sh | sh"
