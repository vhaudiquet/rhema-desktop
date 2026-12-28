#!/usr/bin/env bash
# Publish the channel manifests for one version: for each channel
# (desktop, broker), hash every tarball its version prefix holds, as
# served, write the version directory's checksums.txt, and rewrite the
# channel manifest's binaries table.
#
#   .gitea/scripts/publish-manifest.sh 0.1.0
#   .gitea/scripts/publish-manifest.sh 0.1.0 --keep-stable
#
# The channels live under the desktop/ and broker/ prefixes of the
# get.rhema.rs bucket, away from the rhema code channel at the bucket
# root. The release-manifest job calls this without flags to repoint
# each stable pointer at VERSION; the manifest workflow (workflow_dispatch)
# calls it to recover a release whose legs cannot be re-run. A platform
# published outside the matrix (a Mac running .gitea/scripts/publish-binary.sh)
# passes --keep-stable so publishing an older version's platform never
# moves stable back from a newer release.
set -euo pipefail

version="${1:?usage: publish-manifest.sh VERSION [--keep-stable]}"
shift
keep_stable=no
for arg in "$@"; do
  case "$arg" in
    --keep-stable) keep_stable=yes ;;
    *) echo "publish-manifest: unknown argument: $arg" >&2; exit 1 ;;
  esac
done

endpoint="${RHEMA_DIST_S3_ENDPOINT:-https://s3.rhema.rs}"
base="${RHEMA_DIST_BASE:-https://get.rhema.rs}"
base="${base%/}"
bucket="get"

# sha256: coreutils' name; shasum -a 256: what macOS ships.
hash_file() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1"
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$1"
  else
    echo "publish-manifest: sha256sum or shasum is required" >&2
    exit 1
  fi
}

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

for channel in desktop broker; do
  artifact="rhema-$channel"
  prefix="$channel"
  dir="$tmp/$channel"
  mkdir -p "$dir"

  # Whatever the legs uploaded, plus any platform built outside this
  # matrix: the prefix is the set, not this file.
  names=$(aws s3 ls "s3://$bucket/$prefix/$version/" --endpoint-url "$endpoint" |
    awk '{print $4}' | sed -n "s/^$artifact-\(.*\)\.tar\.gz$/\1/p" | sort)
  for required in linux-amd64 linux-arm64; do
    echo "$names" | grep -qx "$required" ||
      { echo "no $artifact-$required.tar.gz under $prefix/$version" >&2; exit 1; }
  done
  for name in $names; do
    curl -fsSL "$base/$prefix/$version/$artifact-$name.tar.gz" \
      -o "$dir/$artifact-$name.tar.gz"
  done
  # Installers wrap the same built desktop binary as the tarball. They
  # stay out of the manifest's binaries table, which the shell
  # installer parses, but the version checksums cover them as served.
  extras=$(aws s3 ls "s3://$bucket/$prefix/$version/" --endpoint-url "$endpoint" |
    awk '{print $4}' | grep -E "^$artifact-.*\.(dmg|exe)$" | sort || true)
  for extra in $extras; do
    curl -fsSL "$base/$prefix/$version/$extra" -o "$dir/$extra"
  done
  (cd "$dir" && for f in "$artifact"-*.tar.gz $extras; do hash_file "$f"; done > checksums.txt)

  stable="$version"
  if [ "$keep_stable" = yes ]; then
    stable="$(curl -fsSL "$base/$prefix/manifest.json" 2>/dev/null |
      sed -n 's/.*"stable"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' | head -1)" || true
    [ -n "$stable" ] || stable="$version"
  fi

  # One artifact per line, on the same line as its name: the installer
  # parses the manifest with line-wise sed, so reformatting this through
  # json.dumps breaks every install.
  {
    printf '{\n  "stable": "%s",\n  "binaries": {\n' "$stable"
    first=1
    for name in $names; do
      if [ "$first" -eq 1 ]; then first=0; else printf ',\n'; fi
      sha="$(hash_file "$dir/$artifact-$name.tar.gz" | awk '{print $1}')"
      printf '    "%s-%s": {"url": "%s/%s/%s/%s-%s.tar.gz", "sha256": "%s"}' \
        "$artifact" "$name" "$base" "$prefix" "$version" "$artifact" "$name" "$sha"
    done
    printf '\n  }\n}\n'
  } > "$dir/manifest.json"
  aws s3 cp "$dir/checksums.txt" "s3://$bucket/$prefix/$version/" --endpoint-url "$endpoint"
  aws s3 cp "$dir/manifest.json" "s3://$bucket/$prefix/manifest.json" --endpoint-url "$endpoint"
done
