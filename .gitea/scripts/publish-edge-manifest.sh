#!/usr/bin/env bash
# Publish the edge channel manifests for one green main commit: for
# each channel (desktop, broker), hash every tarball its edge/<sha>
# prefix holds, as served, write that prefix's checksums.txt, rewrite
# <channel>/edge/manifest.json with the edge pointer at SHA, and prune
# old edge prefixes.
#
#   .gitea/scripts/publish-edge-manifest.sh <sha>
#
# The workflow's edge-manifest job calls this once every CI platform
# leg has uploaded; a Mac runs it through .gitea/scripts/publish-edge-binary.sh
# after adding the darwin tarballs to the same prefix.
#
# Retention: the newest RHEMA_EDGE_KEEP edge prefixes are kept (3 by
# default) plus the one the manifest names, so an installer that read
# the previous manifest a moment ago can still download its tarball.
# The manifests are written before the pruning runs, for the same
# reason.
set -euo pipefail

sha="${1:?usage: publish-edge-manifest.sh SHA}"
[[ "$sha" =~ ^[0-9a-f]{12}$ ]] ||
  { echo "publish-edge-manifest: SHA must be a 12-character commit id: $sha" >&2; exit 1; }

endpoint="${RHEMA_DIST_S3_ENDPOINT:-https://s3.rhema.rs}"
base="${RHEMA_DIST_BASE:-https://get.rhema.rs}"
base="${base%/}"
bucket="get"
keep="${RHEMA_EDGE_KEEP:-3}"

say() { printf '%s\n' "$*"; }

hash_file() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1"
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$1"
  else
    echo "publish-edge-manifest: sha256sum or shasum is required" >&2
    exit 1
  fi
}

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

for channel in desktop broker; do
  artifact="rhema-$channel"
  prefix="$channel/edge"
  dir="$work/$channel"
  mkdir -p "$dir"

  # Whatever the legs uploaded, plus any platform built outside this
  # matrix (a Mac): the prefix is the set, not this file.
  names=$(aws s3 ls "s3://$bucket/$prefix/$sha/" --endpoint-url "$endpoint" |
    awk '{print $4}' | sed -n "s/^$artifact-\(.*\)\.tar\.gz$/\1/p" | sort)
  [ -n "$names" ] ||
    { echo "no $artifact tarballs under $prefix/$sha/" >&2; exit 1; }
  for required in linux-amd64 linux-arm64; do
    echo "$names" | grep -qx "$required" ||
      { echo "no $artifact-$required.tar.gz under $prefix/$sha" >&2; exit 1; }
  done
  for name in $names; do
    curl -fsSL "$base/$prefix/$sha/$artifact-$name.tar.gz" \
      -o "$dir/$artifact-$name.tar.gz"
  done
  # Installers wrap the same built desktop binary as the tarball. They
  # stay out of the manifest's binaries table, which the shell
  # installer parses, but the edge prefix's checksums cover them.
  extras=$(aws s3 ls "s3://$bucket/$prefix/$sha/" --endpoint-url "$endpoint" |
    awk '{print $4}' | grep -E "^$artifact-.*\.(dmg|exe)$" | sort || true)
  for extra in $extras; do
    curl -fsSL "$base/$prefix/$sha/$extra" -o "$dir/$extra"
  done
  (cd "$dir" && for f in "$artifact"-*.tar.gz $extras; do hash_file "$f"; done > checksums.txt)

  # One artifact per line, on the same line as its name: the installer
  # parses the manifest with line-wise sed, so reformatting this through
  # json.dumps breaks every install.
  {
    printf '{\n  "edge": "%s",\n  "binaries": {\n' "$sha"
    first=1
    for name in $names; do
      if [ "$first" -eq 1 ]; then first=0; else printf ',\n'; fi
      sum="$(hash_file "$dir/$artifact-$name.tar.gz" | awk '{print $1}')"
      printf '    "%s-%s": {"url": "%s/%s/%s/%s-%s.tar.gz", "sha256": "%s"}' \
        "$artifact" "$name" "$base" "$prefix" "$sha" "$artifact" "$name" "$sum"
    done
    printf '\n  }\n}\n'
  } > "$dir/manifest.json"

  aws s3 cp "$dir/checksums.txt" "s3://$bucket/$prefix/$sha/" --endpoint-url "$endpoint"
  aws s3 cp "$dir/manifest.json" "s3://$bucket/$prefix/manifest.json" --endpoint-url "$endpoint"
done
say "published edge $sha for desktop and broker"

# Prune after the flips, never before. Ages come from the objects, not
# the names: a commit id carries no order, so the last write under a
# prefix is the only thing that says which builds are old.
for channel in desktop broker; do
  dead=$(aws s3api list-objects-v2 \
    --bucket "$bucket" --prefix "$channel/edge/" --max-keys 1000 \
    --query 'Contents[].[Key,LastModified]' --output text \
    --endpoint-url "$endpoint" |
    awk -v prefix="$channel/edge/" '
      index($1, prefix) == 1 {
        rest = substr($1, length(prefix) + 1)
        split(rest, p, "/")
        if (p[1] ~ /^[0-9a-f]+$/ && $2 > seen[p[1]]) seen[p[1]] = $2
      }
      END { for (s in seen) printf "%s %s\n", seen[s], s }' |
    sort -r | awk -v keep="$keep" -v current="$sha" 'NR > keep && $2 != current { print $2 }')

  for old in $dead; do
    # One multi-object delete per prefix, not `s3 rm`: a single-object
    # DELETE signs a content-length that the request never carries, and
    # this bucket's gateway rejects the signature for exactly that.
    keys=$(aws s3api list-objects-v2 --bucket "$bucket" \
      --prefix "$channel/edge/$old/" \
      --query 'Contents[].Key' --output text --endpoint-url "$endpoint")
    [ -n "$keys" ] && [ "$keys" != "None" ] || continue
    {
      printf '{"Objects":['
      sep=
      for key in $keys; do
        printf '%s{"Key":"%s"}' "$sep" "$key"
        sep=,
      done
      printf '],"Quiet":true}'
    } > "$work/delete.json"
    aws s3api delete-objects --bucket "$bucket" --delete "file://$work/delete.json" \
      --endpoint-url "$endpoint" >/dev/null
    say "pruned $channel/edge/$old"
  done
done
