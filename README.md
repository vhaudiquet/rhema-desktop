<div align="center">
<b>ῥῆμα, "the spoken word": words that do things.</b>
</div>

<br>

<div align="center">
<img src=".github/img/a1-breath-dark.png" width="100">

<br>

<a href="https://rhema.rs">rhema.rs</a>
</div>

<br>

<h1 align="center">Rhema Desktop</h1>

<br>

Rhema Desktop is a desktop app allowing you to interact with an AI agent that acts on your computer.

<img align="center" src=".github/img/rhema-desktop-shot.png">

## Crates

The workspace is split along the seams of the app:

- `crates/rhema-acp-client` drives `rhema acp`, remote SSH attachments, config,
  and the reduced conversation state. It has no Rune or window dependency.
- `crates/rhema-broker-protocol` owns the public broker wire envelope, framing,
  handshake, and local transport.
- `crates/rhema-broker` is the headless `rhema-broker` daemon: it owns the ACP
  client, snapshots, and fan-out to attached windows.
- `crates/rhema-desktop-panels` contains the Rune panels, view state, and scene
  fixtures. It exports the transcript, composer, sidebar, and other panels
  separately as well as the full desktop composition.
- The root `rhema-desktop` package is the thin Rune host: arguments, worker
  startup, fonts, window chrome, `root()`, and the window lifecycle.

## Install

Linux (amd64, arm64) and macOS (amd64, arm64):

```sh
curl -fsSL https://get.rhema.rs/desktop.sh | sh
```

Windows (amd64), in PowerShell:

```powershell
irm https://get.rhema.rs/desktop.ps1 | iex
```

On Linux and macOS the installer puts `rhema-desktop` in `~/.local/bin`, or
in `/usr/local/bin` with `--system`. The shell installer also runs under Git
Bash/MSYS2/Cygwin. On Windows the PowerShell installer puts
`rhema-desktop.exe` in `%LOCALAPPDATA%\Programs\rhema` and adds that
directory to the user PATH. Both installers also install `rhema` through the
code channel when it is missing, since the desktop runs `rhema acp`. Run
`rhema-desktop` inside a project directory.

Release artifacts also include a macOS DMG (`Rhema Desktop.app` with an
Applications shortcut) and a Windows setup executable. The setup installs per
user into `%LOCALAPPDATA%\Programs\rhema`, adds a Start Menu entry and an
uninstaller, and installs `rhema` from the code channel when it is missing.

The broker is a separate artifact for the machine it runs on: a macOS arm64
desktop connecting to a linux amd64 host needs the linux amd64 broker there,
not a copy built beside the desktop. When the remote host has no broker (or
one from an incompatible build), the desktop runs the broker channel's
installer on that host: it detects the remote platform, verifies and
installs the broker artifact for it, and installs `rhema` through the code
channel when it is missing. To provision a host ahead of time, run the same
installer on that host:

```sh
curl -fsSL https://get.rhema.rs/broker.sh | sh
```

On Windows (amd64):

```powershell
irm https://get.rhema.rs/broker.ps1 | iex
```

For a host the broker channel cannot or should not reach, set
`RHEMA_DESKTOP_BROKER` to a broker binary built for that host (a local build
or an airgapped copy); the desktop uploads it instead.

## Releasing

A `v*` tag runs `.gitea/workflows/release.yaml`. It checks that the tag matches
the version in `Cargo.toml` (inherited by every workspace crate), builds the
linux-amd64, linux-arm64, and windows-amd64 desktop and broker artifacts,
verifies the native binaries report the tag's version, uploads them to
`s3.rhema.rs` under `desktop/<version>/` and `broker/<version>/`, and
rewrites `desktop/manifest.json` and `broker/manifest.json` with the stable
pointer. Tags with a prerelease suffix publish nothing.

Each desktop tarball carries `rhema-desktop` (or `rhema-desktop.exe` on
Windows) and `LICENSE`; each broker tarball carries `rhema-broker` (or
`rhema-broker.exe`) and `LICENSE`.

The Windows leg also builds `rhema-desktop-windows-amd64-setup.exe` with
`scripts/package-windows-installer.sh` and uploads it beside the tarball.
On a version tag, `.github/workflows/darwin-arm64.yaml` builds
`rhema-desktop-darwin-arm64.tar.gz`, `rhema-broker-darwin-arm64.tar.gz` and
`rhema-desktop-darwin-arm64.dmg` on the GitHub mirror's arm64 macOS runner
and attaches them to the GitHub release. The release workflow's
`darwin-to-s3` job imports those assets into the matching version prefixes
and includes the DMG in the desktop version checksums. Push the tag to the
GitHub mirror as well as the Gitea origin so the build runs.
`scripts/package-macos-dmg.sh` builds `rhema-desktop-darwin-<arch>.dmg` from
a built binary on a Mac. The installer scripts wrap the same built
`rhema-desktop` artifact the tarballs carry.

`darwin-amd64` and the edge macOS artifacts are still built on a Mac and
published with:

```sh
scripts/publish-binary.sh --version 0.1.0 --upload
```

That adds the host's `rhema-desktop-darwin-<arch>.tar.gz` and
`rhema-broker-darwin-<arch>.tar.gz` (and the DMG on macOS) to their version
prefixes and rewrites both manifests from every tarball each prefix holds,
keeping the stable pointers. The manifest workflow republishes the manifests
for a version already uploaded.

### Edge channel

Every push to `main` that passes CI also publishes the edge channel:
linux-amd64, linux-arm64, and windows-amd64 desktop and broker
artifacts under `desktop/edge/<commit>/` and `broker/edge/<commit>/`,
and repoints `desktop/edge/manifest.json` and `broker/edge/manifest.json`
at the 12-character commit id. Install the edge build with:

```sh
curl -fsSL https://get.rhema.rs/desktop.sh | sh -s -- --edge
curl -fsSL https://get.rhema.rs/broker.sh | sh -s -- --edge
```

On Windows:

```powershell
& ([scriptblock]::Create((irm https://get.rhema.rs/desktop.ps1))) -Edge
& ([scriptblock]::Create((irm https://get.rhema.rs/broker.ps1))) -Edge
```

The macOS edge artifacts are built on a Mac from the commit the edge
manifest currently names and added to the same prefix:

```sh
scripts/publish-edge-binary.sh --upload
```

That packages the desktop and broker tarballs for the host platform,
uploads them under `desktop/edge/<commit>/` and `broker/edge/<commit>/`,
and rewrites both edge manifests from every platform each prefix holds.
It refuses to repoint the manifest if `main` moved while it was
building, so rerun it if that happens.
