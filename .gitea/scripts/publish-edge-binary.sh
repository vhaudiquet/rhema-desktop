#!/bin/sh
# Publishes one platform's rhema-desktop and rhema-broker artifacts to
# the edge channels, for a host the Linux CI matrix cannot build (a
# Mac, which builds darwin-arm64 or darwin-amd64 with the host
# toolchain).
#
#   .gitea/scripts/publish-edge-binary.sh
#   .gitea/scripts/publish-edge-binary.sh --upload
#
# The channel is keyed by the 12-character commit id the edge manifest
# currently names (the newest green main build, published by CI). The
# build comes from that commit in a temporary worktree, so the caller's
# checkout stays as it was. On macOS the desktop also gets a DMG with
# Rhema Desktop.app, and on Windows a setup executable when makensis is
# present. With --upload it adds the desktop artifacts under
# desktop/edge/<sha>/ and the broker tarball under broker/edge/<sha>/,
# then rewrites both edge manifests from every platform their prefixes
# hold.
#
# Run it after the main CI run has published the Linux and Windows legs
# for that commit. The credentials are the pair the release workflow
# uses; the rhema-dist chart's NOTES prints the kubectl line that reads
# them.
set -eu

BASE="${RHEMA_DIST_BASE:-https://get.rhema.rs}"
ENDPOINT="${RHEMA_DIST_S3_ENDPOINT:-https://s3.rhema.rs}"
BUCKET="${RHEMA_DIST_BUCKET:-get}"

say() { printf '%s\n' "$*"; }
die() { printf 'publish-edge-binary: %s\n' "$*" >&2; exit 1; }

usage() {
  cat <<'USAGE'
publish-edge-binary: build one platform's rhema-desktop and
rhema-broker artifacts from the commit the edge channel names and
publish them.

  --repo PATH       the rhema-desktop checkout to build from (default: .)
  --upload          upload the tarballs and rewrite the edge manifests
  -h, --help        this text

Builds with the host toolchain (native: no cross flags) from a
temporary worktree at the edge manifest's commit, leaving the caller's
checkout as it was. Packages rhema-desktop-<platform>.tar.gz with
rhema-desktop, LICENSE, and on Linux the desktop launcher and icons under
share/, and rhema-broker-<platform>.tar.gz with rhema-broker and LICENSE.
With --upload adds the desktop tarball under
desktop/edge/<commit>/, the broker tarball under broker/edge/<commit>/,
and rewrites both edge manifests from every tarball each prefix holds.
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

edge_pointer() {
  curl -fsSL "$BASE/desktop/edge/manifest.json" 2>/dev/null |
    sed -n 's/.*"edge"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' | head -1
}

repo=.
upload=no
while [ $# -gt 0 ]; do
  case $1 in
    --repo) repo=${2:-}; shift 2 ;;
    --upload) upload=yes; shift ;;
    -h|--help) usage; exit 0 ;;
    *) die "unknown argument: $1 (see --help)" ;;
  esac
done

[ -d "$repo" ] || die "$repo is not a directory"
repo="$(cd "$repo" && pwd)"
script_repo="$(cd "$(dirname "$0")/../.." && pwd)"
git -C "$repo" rev-parse --git-dir >/dev/null 2>&1 ||
  die "$repo is not a git checkout (point --repo at one)"

sha="$(edge_pointer)" || true
[ -n "$sha" ] ||
  die "no edge manifest at $BASE/desktop/edge/manifest.json; wait for the main CI run to publish it"

if ! git -C "$repo" rev-parse -q --verify "$sha^{commit}" >/dev/null 2>&1; then
  say "commit $sha is not in $repo; fetching origin ..."
  git -C "$repo" fetch --quiet origin main >/dev/null 2>&1 || true
  git -C "$repo" rev-parse -q --verify "$sha^{commit}" >/dev/null 2>&1 ||
    die "commit $sha from the edge manifest is not in $repo"
fi

tmp=
worktree=
cleanup() {
  if [ -n "${worktree:-}" ]; then
    git -C "$repo" worktree remove --force "$worktree" >/dev/null 2>&1 ||
      rm -rf "$worktree"
  fi
  [ -z "${tmp:-}" ] || rm -rf "$tmp"
  if [ -n "${worktree:-}" ]; then
    git -C "$repo" worktree prune >/dev/null 2>&1 || true
  fi
}
trap cleanup EXIT

tmp="$(mktemp -d)"
worktree="$tmp/rhema-desktop-edge-$sha"
say "checking edge $sha out into a temporary worktree ..."
git -C "$repo" worktree add --quiet --detach "$worktree" "$sha" ||
  die "cannot check $sha out"
src="$worktree"

host="$(rustc -vV | sed -n 's/^host: //p')"
name="$(platform "$host")" || die "no channel name for host $host"
exe=
case $name in windows-*) exe=.exe ;; esac
desktop_bundle="rhema-desktop-$name"
broker_bundle="rhema-broker-$name"
version="$(awk -F'"' '/^version =/{print $2; exit}' "$src/Cargo.toml")"

# Share the checkout's target dir: dependencies, the expensive half of a
# release build, are reused across the worktree.
target_dir="${CARGO_TARGET_DIR:-$repo/target}"
case "$target_dir" in
  /*) ;;
  *) target_dir="$(pwd)/$target_dir" ;;
esac
say "building rhema-desktop and rhema-broker for edge $sha ($host) from $src ..."
(cd "$src" && CARGO_TARGET_DIR="$target_dir" cargo build --locked --release \
  -p rhema-desktop -p rhema-broker)

desktop_pkg="$target_dir/publish/desktop/edge/$sha"
broker_pkg="$target_dir/publish/broker/edge/$sha"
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

# The edge pointer may have moved while this build ran. Publishing the
# older commit's manifest then would point --edge back at stale code;
# leave the newer pointer alone and let the caller rerun.
current="$(edge_pointer)" || true
if [ "$current" != "$sha" ]; then
  say "the edge manifest now names ${current:-nothing}, not $sha; nothing uploaded"
  say "rerun to publish the new commit's platform"
  exit 1
fi

aws s3 cp "$desktop_pkg/$desktop_bundle.tar.gz" "s3://$BUCKET/desktop/edge/$sha/" --endpoint-url "$ENDPOINT"
if [ -n "$extra" ]; then
  aws s3 cp "$extra" "s3://$BUCKET/desktop/edge/$sha/" --endpoint-url "$ENDPOINT"
fi
aws s3 cp "$broker_pkg/$broker_bundle.tar.gz" "s3://$BUCKET/broker/edge/$sha/" --endpoint-url "$ENDPOINT"

# Hash every platform each edge prefix holds, as served, and flip the
# manifests; the script keeps the current commit and prunes old ones.
bash "$script_repo/.gitea/scripts/publish-edge-manifest.sh" "$sha"

say ""
say "published $desktop_bundle at $BASE/desktop/edge/$sha/$desktop_bundle.tar.gz"
say "published $broker_bundle at $BASE/broker/edge/$sha/$broker_bundle.tar.gz"
say "install desktop (edge): curl -fsSL $BASE/desktop.sh | sh -s -- --edge"
say "install broker (edge) on a host: curl -fsSL $BASE/broker.sh | sh -s -- --edge"
