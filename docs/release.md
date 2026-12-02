# Releases and the feed

Taco publishes two channels on GitHub Releases of this repository. The installer
(`object-pl/taco-installer`, `DESIGN.md`, section "The feed") reads them.

| Channel | Trigger | Built from | Assets live in | Version |
|---|---|---|---|---|
| stable | a tag `v*` | the tagged commit | the release of the tag | the tag without `v`, e.g. `0.1.0` |
| preview | every night at 01:23 UTC, and `workflow_dispatch` | `develop` (a dispatch: the branch it is started from) | the rolling pre-release `preview`, whose tag moves to the built commit | `0.0.0-preview.<YYYYMMDD>.<run number>` |

The workflow is `.github/workflows/release.yml`. GitHub runs a schedule only from the workflow file on the
default branch (`main`), so the nightly build starts once `develop` has been merged into `main`; a
dispatch needs the file there too. The scheduled run checks out `develop`.

## Packages

| Package | Target | Archive | Contents (at the top level, no wrapping folder) |
|---|---|---|---|
| `taco-editor` | `x86_64-pc-windows-msvc` | `taco-editor-<version>-x86_64-pc-windows-msvc.zip` | `taco.exe` |
| `taco-editor` | `x86_64-unknown-linux-gnu` | `taco-editor-<version>-x86_64-unknown-linux-gnu.tar.zst` | `taco` |
| `taco-node` | `x86_64-pc-windows-msvc` | `taco-node-<version>-x86_64-pc-windows-msvc.zip` | `taco-tray.exe`, `taco-node.exe` |
| `taco-node` | `x86_64-unknown-linux-gnu` | `taco-node-<version>-x86_64-unknown-linux-gnu.tar.zst` | `taco-node` |
| `taco-android` | `aarch64-linux-android` | `taco-android-<version>-aarch64-linux-android.apk` | the signed APK (`pl.taco.editor`) |

Every desktop archive also holds `LICENSE`, `THIRD-PARTY-NOTICES.txt` (the licence texts of the crates in
the binaries, from `cargo about` with `about.toml` and `about.hbs`) and `licenses/` (the font and icon
licences of `assets/fonts`). Linux archives are `tar.zst` because the installer's design names that
format; the Linux binaries are built on Ubuntu 22.04 and need glibc 2.35 or newer. Windows binaries link
the C runtime statically. `scripts/package-release.sh` makes an archive from a cargo `release` folder.

`release/packages.json` holds what the feed says besides the archives: title, licence, dependencies and
the workloads. A package without an archive in a run is left out of the feed, and so is a workload
without packages. The workspace version is `0.0.0`; the version of a release is the one in the file
names and the feed, and it is not written into the binaries yet.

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
