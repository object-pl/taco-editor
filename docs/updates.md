# Updates inside Taco

The editor looks at the signed release feed of its channel and tells the person when a newer version exists. Nothing
is downloaded or installed without the person saying yes, except under the one setting that is the person's standing
consent (`updates.install`, off by default). The feed, its signature and the verified download are in
`crates/taco-update` (`docs/release.md`, "Updates from inside the editor"); this page is the editor's side.

## What the person sees

- A notice under the top bar: "Taco 0.1.1 is available" with the buttons **Update now** and **Later**. It is a polite
  live region, so a screen reader says it once, and the status line says the same sentence. **Later** puts the notice
  away until the next start or the next version.
- **Settings > Check for updates** (and "Settings: Check for updates" in the palette) looks at the feed at once, whatever
  the two settings say, and says the result in the status line: a version is available, or "Taco x is up to date", or why
  the check failed.
- **Settings > Check for updates automatically** (check box, on by default, `updates.check`): one look at start and one
  every six hours. Never on a network that the system calls metered (Android tells; a desktop cannot), where it tries
  again after five minutes. Off: only the command looks.
- **Settings > Install updates without asking** (check box, off by default, `updates.install`). See below.
- "Settings: Install the available update" in the palette does what **Update now** does, for the keyboard.

A build without a release version (`cargo build` on a developer's machine) takes no updates: "Check for updates" says
how to get a release instead. The version is `TACO_VERSION`, set by `release.yml` (see `docs/release.md`).

## After "Update now"

Android (`Platform::can_install_packages`):

1. If Taco may not install packages ("Install unknown apps" for Taco), a dialog explains it and **Open settings** opens
   the system's screen for Taco. After allowing it, the person chooses Update now again. This is asked the first time
   only, and nothing is downloaded before the permission is there.
2. The APK for the device (`taco-android`, `aarch64-linux-android` in the feed) is downloaded from the release and its
   size and SHA-256 are checked against the signed feed. A file that differs is deleted.
3. Files with unsaved changes are saved first when "auto_save" is on; with it off a dialog asks ("Save all and update" or
   Cancel). The session snapshot is taken as it is whenever the app goes to the background, which the system's
   confirmation causes.
4. The file goes to the system's package installer (`Platform::install_package`; on Android a `PackageInstaller` session
   made by `UpdateInstaller.java`, whose answers `UpdateReceiver.java` takes and `crates/taco-platform-android/src/update.rs`
   passes on; the manifest has `REQUEST_INSTALL_PACKAGES` and `ACCESS_NETWORK_STATE`). Android shows its own confirmation,
   which is the consent. Declining brings the notice back. A successful installation replaces the running app; Taco has to be opened again.

Desktops (Windows, Linux), where the Taco installer manages the install:

1. Without the installer (a build from source) a dialog says how to update instead.
2. Unsaved files are saved first (or asked about, as above).
3. The editor starts a detached shell that waits until the editor's process has ended and then runs
   `taco-installer --channel <channel> update`, and the editor closes. The installer refuses to replace a running editor,
   which is why the editor does not call it directly. What the installer prints is in `update.log` next to
   `machine.toml`. The editor is not started again; the installer's shortcut or the launcher starts the new version.

The APK has to be signed with the key of the installed app, or Android refuses it and the status line says why (for
example "INSTALL_FAILED_UPDATE_INCOMPATIBLE"). A tablet with a debug-signed `pl.taco.editor` has to uninstall it once, as
`docs/release.md` says; releases are signed with the release key, so updates from one release to the next install over
each other and keep the data.

## Install updates without asking

The notice is shown all the same. The installation starts only at a safe moment: no file with unsaved changes, no menu,
palette or dialog open, and not on a metered network. On a desktop the notice counts down fifteen seconds first and has
**Cancel** (the same as Later) and **Update now**; the countdown waits while a moment is not safe. On Android the download
starts at once and the system's confirmation follows. Each version is tried once per run, so a refusal does not repeat.

`updates.install` is read from the machine file only. The group file is written by other devices, and a project file
comes with a repository; neither can give this device a standing consent. `updates.check` is read from the group and the
machine files, and a project cannot turn it off.

```toml
# machine.toml
[updates]
check = true      # look at start and every six hours
install = false   # true: install at a safe moment without the question
```

## Tests

- `cargo test -p taco-app --test updates`: the notice, Later, the schedule (start, six hours, switched off, metered),
  the command in the menu and the palette, a failed check, a build without a version or a source, the Android flow
  (download, hand-over, permission asked early and late, refusal, cancel, unsaved files with and without auto save), the
  desktop flow (installer started with the right channel and log, closing, no installer, installer that does not start,
  unsaved files) and Install updates without asking (countdown, Cancel, unsaved file, Android, once per version,
  metered).
- `cargo test -p taco-platform`: the installer's reports (confirming keeps the wait open, the last report ends it).
- `cargo test -p taco-app settings`: the two settings and where they are read from.
- The check, signature, versions and download: `cargo test -p taco-update`.
- Not covered by a test, because they need a device: the `PackageInstaller` session, the permission screen and the system's
  dialog. `javac --release 17 -Xlint:all` and the CI build of the APK check that the Java compiles and the library links.
  By hand, on a tablet with a release-signed Taco that is older than the preview feed (`adb` is not needed):
  1. Settings > Check for updates: the notice "Taco x is available" appears.
  2. Update now: the dialog about "Install unknown apps" appears the first time; Open settings shows the screen of Taco;
     allow it and go back; Update now again downloads and Android asks "Do you want to update this app?".
  3. Decline: the notice comes back and the status line says the installation was cancelled. Accept: Android replaces the
     app and Taco has to be opened again; the open folders, the group and the settings are still there.
  4. With a file that has unsaved changes and auto save off, Update now asks "Save all and update" first.
