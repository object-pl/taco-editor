# Releases and the feed

Taco publishes two channels on GitHub Releases of this repository. The installer
(`object-pl/taco-installer`, `DESIGN.md`, section "The feed") reads them.

| Channel | Trigger | Built from | Assets live in | Version |
|---|---|---|---|---|
| stable | a tag `v*` | the tagged commit | the release of the tag | the tag without `v`, e.g. `0.1.0` |
| preview | every night at 01:23 UTC, and `workflow_dispatch` | `develop` (a dispatch: the branch it is started from) | the rolling pre-release `preview`, whose tag moves to the built commit | `<next patch after the latest stable>-preview.<YYYYMMDD>.<run number>`, e.g. `0.1.1-preview.20261203.19` after v0.1.0 (`0.0.0-…` before the first stable release) |

The workflow is `.github/workflows/release.yml`. GitHub runs a schedule only from the workflow file on the
default branch (`main`), so the nightly build starts once `develop` has been merged into `main`; a
dispatch needs the file there too. The scheduled run checks out `develop`.

## Packages

| Package | Target | Archive | Contents (at the top level, no wrapping folder) |
|---|---|---|---|
| `taco-editor` | `x86_64-pc-windows-msvc` | `taco-editor-<version>-x86_64-pc-windows-msvc.zip` | `taco.exe` |
| `taco-editor` | `x86_64-unknown-linux-gnu` | `taco-editor-<version>-x86_64-unknown-linux-gnu.tar.zst` | `taco`, `share/icons/hicolor/<size>x<size>/apps/taco.png` (16 to 256 px) |
| `taco-node` | `x86_64-pc-windows-msvc` | `taco-node-<version>-x86_64-pc-windows-msvc.zip` | `taco-tray.exe`, `taco-node.exe` |
| `taco-node` | `x86_64-unknown-linux-gnu` | `taco-node-<version>-x86_64-unknown-linux-gnu.tar.zst` | `taco-tray`, `taco-node` |
| `taco-agent` | `x86_64-pc-windows-msvc` | `taco-agent-<version>-x86_64-pc-windows-msvc.zip` | `taco-agent.exe` |
| `taco-agent` | `x86_64-unknown-linux-gnu` | `taco-agent-<version>-x86_64-unknown-linux-gnu.tar.zst` | `taco-agent` |
| `taco-android` | `aarch64-linux-android` | `taco-android-<version>-aarch64-linux-android.apk` | the signed APK (`pl.taco.editor`) |
| `rust-analyzer` | both desktop targets | `<package>-<pinned version>-<target>.zip` / `.tar.zst` | see "Upstream packages" |

Every desktop archive also holds `LICENSE` and `THIRD-PARTY-NOTICES.txt` (the licence texts of the crates in
the binaries, from `cargo about` with `about.toml` and `about.hbs`); the archives of `taco-editor` and `taco-node` hold `licenses/` (the font and icon
licences of `assets/fonts`), the one of `taco-agent` does not, because the agent has neither. Linux archives are `tar.zst` because the installer's design names that
format; the Linux binaries are built on Ubuntu 22.04 and need glibc 2.35 or newer. Windows binaries link
the C runtime statically. `scripts/package-release.sh` makes an archive from a cargo `release` folder.

`release/packages.json` holds what the feed says besides the archives: title, licence, dependencies, an optional
`version` (the pin of an upstream package, see below) and the workloads. A package without an archive in a run is left out of the feed, and so is a workload
without packages. The workspace version is `0.0.0`; the version of a release is the one in the file
names and the feed. Every program carries the version of its release, set by
the build as `TACO_VERSION` (see "Updates from inside the editor"), and prints it for `--version`
(`taco_agents::build_version`); a build without it is a development build and prints `0.0.0`.
`scripts/package-release.sh` runs each program with `--version` before it packs it, and the `android` job reads the
version of the APK and looks for `taco-build-version=<version>;` in its library. A program that says another version stops the release: `publish`
needs all of these jobs.

`taco-agent` is built from `crates/taco-agent` in the same two jobs as the editor and the node and is listed with
its own version, the one of the release. The workload `agents` holds only `taco-agent`: Kilo CLI and `node-runtime` were
dropped on 2026-12-03, so the installer and the feed carry no Node.js. The installer writes the `[agents.kinds.taco]` entry
of `machine.toml` for it (`docs/agents.md`, "Taco agent").

What the Linux installer needs from the archives (the installer repository describes what it does with them): the editor
archive holds the icons in the icon-theme layout, `share/icons/hicolor/<size>x<size>/apps/taco.png`, made from
`assets/icons/rustaco.png` with `make-icon` of the installer repository (`cargo run -p make-icon -- assets/icons/rustaco.png
assets/icons/hicolor --hicolor taco`, the mark centred in a transparent square, 16, 24, 32, 48, 64, 128 and 256 px) and committed
in `assets/icons/hicolor`. The installer copies them to `~/.local/share/icons/hicolor`, writes
`~/.local/share/applications/pl.taco.editor.desktop` (`Icon=taco`, `StartupWMClass=pl.taco.editor`, "Open with Taco"
for folders) and links `~/.local/bin/taco`. `pl.taco.editor` is the application id that the editor window sets
(`taco-platform-winit`, `Options::app_id`): Wayland shells match a window to its launcher by the file name, X11 shells by
`StartupWMClass`. The node archive holds `taco-tray` next to `taco-node`; the installer starts the tray after an install and
registers it for the login of the user in `~/.config/autostart/taco-tray.desktop`, the file the tray's own menu writes too.
The Windows archives need no such files: the icon is in the `.exe`.

## Upstream packages

One package is not built from this repository. Its pin is in `release/upstream.json`; the jobs
`upstream-windows` and `upstream-linux` of the workflow run `scripts/package-upstream.sh <package> <target> dist` for each
and the `publish` job puts the archives on the release next to the others. The feed lists them like any package: the
URL is an asset of the release of the channel (not an upstream URL, which differs from the sentence in the installer's
`DESIGN.md`), the `sha256` is the one of the Taco-built archive, and `version` is the pinned upstream version, not the
version of the release. The installer reads only `.zip` and `.tar.zst` archives with the files at the top level;
rust-analyzer ships a `.gz` on Linux, so a repackaging is needed in any case. The script reads the pins with `jq`, which the GitHub runners have.

| Package | Pin | Licence | Contents of the archive | Source of the pin |
|---|---|---|---|---|
| `rust-analyzer` | 0.3.3138 (tag 2026-11-30) | MIT OR Apache-2.0 | `rust-analyzer[.exe]`, `licenses/LICENSE-MIT`, `licenses/LICENSE-APACHE` (copied from the repository at that tag into `release/licenses/rust-analyzer`) | the sha256 of the files of the GitHub release |

The workloads are `rust` (`rust-analyzer`) and `agents` (`taco-agent`, built here, see "Packages"). Nothing in the feed declares system entries for them; the installer knows them by package id and writes
the `[agents.kinds.taco]` entry of `machine.toml` (`docs/agents.md`).

**Licence rule.** The release and the feed contain only code under a permissive licence (MIT, Apache-2.0, BSD, ISC and
similar). A proprietary agent is not packaged: Claude Code (`@agentclientprotocol/claude-agent-acp` is Apache-2.0, but it
depends on `@anthropic-ai/claude-agent-sdk` and on the platform package that holds the `claude` program, both under
Anthropic's terms) is not in the feed as an archive. The installer fetches such an agent from its publisher on the user's
machine, after the user accepts the publisher's licence.

Size of the archives (Linux / Windows): rust-analyzer 12 / 14 MB.

**Bumping a pin.** Change `version`, `url`, `sha256` in `release/upstream.json`, the same `version` in `release/packages.json`, and the licence files if they changed. The `version` of rust-analyzer is the number its binary reports with `--version` (`rust-analyzer 0.3.3138-standalone` for the tag 2026-11-30, so `0.3.3138`), not the date tag, which stays in `tag` and is used in the download URL; the number has to rise with each pin, because the installer compares versions as semver. `taco-feed` refuses a package version that is not `MAJOR.MINOR.PATCH[-pre]`. A unit test of `taco-feed` fails when the two JSON files
disagree on a version.

**Cost.** The archives are rebuilt only when a pin or a script changes: the jobs restore `dist` from a cache
keyed on the hash of those files. The `publish` job uploads all of them on every preview run, because the preview release deletes
the assets that are not in `dist` (about 330 MB per night, both targets). A stable release uploads them once, to the release of its tag.

## The feed

`taco-feed` (`tools/taco-feed`, not shipped) writes, signs and verifies it:

```
taco-feed keygen --private <file> --public <file>
taco-feed build  --channel stable|preview --version <v> --repo object-pl/taco-editor \
                 --manifest release/packages.json --dir <archives> --out <channel>.json \
                 [--published <2026-12-02T12:00:00Z>] [--installer <json>] [--next-keys <hex,hex>]
taco-feed sign   --key-env TACO_RELEASE_KEY | --key <file>  <channel>.json
taco-feed verify --pub keys/release.pub | --pub-b64 <text>  <channel>.json [<channel>.json.sig] [--ignore-expiry]
```

- The feed is `stable.json` or `preview.json` with the fields of `DESIGN.md`: `format` 1, `channel`,
  `published`, `expires` (30 days after `published`), the packages with `sha256`, `size` and `url` per
  target, the workloads. `installer` and `next_keys` appear only when given.
- The file is written once and signed as written: `<channel>.json.sig` covers its exact bytes.
- Encodings: a key is the standard base64 (with padding) of its 32 raw bytes; the private key is the
  Ed25519 seed. A signature is the base64 of the 64 raw bytes, one line. The installer takes the public
  key as 64 hex characters (the same 32 bytes).
- `verify` checks the signature, `format` and `expires`, and exits non-zero on any failure.

Published files:

```
https://github.com/object-pl/taco-editor/releases/download/feed/stable.json
https://github.com/object-pl/taco-editor/releases/download/feed/stable.json.sig
https://github.com/object-pl/taco-editor/releases/download/feed/preview.json
https://github.com/object-pl/taco-editor/releases/download/feed/preview.json.sig
```

The `feed` release is one release whose assets are replaced on each publish. The archives are uploaded
before the feed, and on the preview channel the archives of earlier nights are deleted after it, so
a feed always points at files that exist. `--clobber` deletes an asset before it uploads the new one,
so a download in that second can fail; the installer retries.

## The installer in the feed

The `installer` block of the feed names the installer package (`taco-installer` and `taco-installer-window`) per target.
`object-pl/taco-installer` builds it and publishes a manifest, which is that block as JSON:

```
https://github.com/object-pl/taco-installer/releases/download/preview/installer-preview.json
https://github.com/object-pl/taco-installer/releases/latest/download/installer-stable.json
```

Next to each manifest lies `installer-<channel>.json.sha256`. The `publish` job runs
`scripts/installer-block.sh <channel> installer.json` before it writes the feed. The script:

1. downloads the manifest of the channel being published; on a 404 it writes nothing and the feed has no `installer`
   block, as before (the first stable feed, before the installer has a stable release);
2. checks the manifest against its `.sha256` file and its shape (a semver `version`; per target an https URL below
   `https://github.com/object-pl/taco-installer/releases/`, a 64-digit sha256, a size);
3. downloads every archive and compares its sha256 and size with the manifest.

A failed check stops the job before anything is published. `taco-feed build --installer installer.json` then copies the
block into the feed, which is signed here with `TACO_RELEASE_KEY`; the installer repository has no key.

The installer's own workflow publishes at 00:23 UTC and this one at 01:23 UTC, so the preview feed of a night carries the
installer built that night. Nothing triggers a feed refresh across the two repositories (that would need a token with
write access to this repository in the other one). A change of the installer that has to reach the feed sooner:
`gh workflow run release.yml --ref develop`. The installer's side is described in
`https://github.com/object-pl/taco-installer/blob/develop/docs/release.md`.

## What a user downloads

| System | Stable | Preview |
|---|---|---|
| Windows | `https://github.com/object-pl/taco-installer/releases/latest/download/TacoSetup.exe` | `https://github.com/object-pl/taco-installer/releases/download/preview/TacoSetup.exe` |
| Linux | `https://github.com/object-pl/taco-installer/releases/latest/download/taco-setup` | `https://github.com/object-pl/taco-installer/releases/download/preview/taco-setup` |

The bootstrapper reads this repository's feed (stable or preview, the channel it was built for), installs the installer
and opens the window, where the workloads and packages are chosen. `TacoSetup.exe` is not code-signed yet, so SmartScreen warns
once. Stable downloads work from the first `v*` tag of both repositories on.

## Updates from inside the editor

The editor looks at the signed feed of its own channel and offers a newer version. Nothing is downloaded or installed
without the person saying yes; the editor's side is in `docs/updates.md`.

- The crate is `crates/taco-update`, used by the editor on Android and on desktops. It reads
  `https://github.com/object-pl/taco-editor/releases/download/feed/<channel>.json` and its `.sig`, and checks, in this
  order: the Ed25519 signature over the exact bytes against the public key built in from `keys/release.pub`, `format`
  1, `channel` (a stable file served as the preview feed is refused), and `expires`. Only then does it read the
  package of the device (`taco-editor` for `x86_64-pc-windows-msvc` and `x86_64-unknown-linux-gnu`, `taco-android` for
  `aarch64-linux-android`) and compare its version with the running one, in semver order.
- The running version is `TACO_VERSION`, which the jobs `windows`, `linux` and `android` of `release.yml` set to the
  version of the release. A version whose pre-release part starts with `preview` follows `preview.json`, any other
  follows `stable.json`. A build without `TACO_VERSION` (a build from source) takes no updates.
- The download is only from `https://github.com/object-pl/taco-editor/releases/download/<tag>/<file>`, goes to a
  `.part` file, is counted and hashed while it is written, and is renamed only when its size and its SHA-256 equal the
  `size` and `sha256` of the signed feed. A file that differs is deleted. The feed already carries both for every
  archive, the APK included, so the feed format did not change for this.
- The signed feed names only the key it was signed with. A key rotation (`--next-keys`, for the installer) does not
  reach the editor: an editor release with the new key in `keys/release.pub` has to come out while the old key still
  signs, or the editors in the field have to be updated by hand.
- On a desktop the editor does not replace itself. It runs `taco-installer --channel <channel> update` through a
  detached shell that waits until the editor has closed, because the installer refuses to replace a running editor.

Tests: `cargo test -p taco-update` (versions and their order, a good and a tampered signature, a wrong channel, an
expired feed, a wrong hash or size, an address outside the repository, cancelling, the desktop command and, with a
stand-in installer, the whole desktop launch).

## Keys

- Release key: the Ed25519 private key is the Actions secret `TACO_RELEASE_KEY` (base64 seed) and has an
  offline copy at `~/.config/taco-release/release-key` of the machine that generated it (to be moved to
  the company vault). The public key is `keys/release.pub`. It never appears in a log: the workflow
  passes it by environment variable and `taco-feed` prints only the public key.
- Android key: the secrets `TACO_ANDROID_KEYSTORE` (base64 of a PKCS12 keystore, alias `taco`, RSA 4096,
  valid until 2056) and `TACO_ANDROID_KEYSTORE_PASSWORD`, with the offline copy next to the release key.
  Gradle reads `TACO_KEYSTORE_FILE`, `TACO_KEYSTORE_PASSWORD`, `TACO_VERSION_CODE` (the run number) and
  `TACO_VERSION_NAME` (`apps/taco/android/app/build.gradle.kts`); without them `assembleRelease` signs
  with the debug key and a local build keeps version code 1. A tablet that has a debug-signed
  `pl.taco.editor` must uninstall it once before the release-signed APK installs over it.
- Rotation: sign the feed with the current key and name the next public key in `--next-keys` (hex); the
  installer then accepts the next key. Replace `TACO_RELEASE_KEY` and `keys/release.pub` after that.

## Releasing

Stable: tag a commit with `v<version>` and push the tag. The workflow builds all packages, creates the
release `v<version>` with generated notes, uploads the archives and replaces `stable.json` and `.sig` in
`feed`.

Preview: nothing to do; `gh workflow run release.yml --ref <branch>` publishes the preview of a branch
at once. A preview from a branch other than `develop` replaces the shared preview until the next night.

Check a published feed:

```
curl -LO https://github.com/object-pl/taco-editor/releases/download/feed/preview.json
curl -LO https://github.com/object-pl/taco-editor/releases/download/feed/preview.json.sig
taco-feed verify --pub keys/release.pub preview.json
```

Tests: `cargo test -p taco-feed` (feed writer, checksums, URLs, expiry, signature and tampering, the
command line).
