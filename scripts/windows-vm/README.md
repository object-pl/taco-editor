# Windows test VM

The VM runs the Windows build of the text-area spike on a Linux host with libvirt (session mode, no root).

## Host requirements

`virsh`, `virt-install` 5 or newer, `swtpm`, OVMF, `xorriso`, ImageMagick (`magick`), `cargo-xwin`
(`cargo install cargo-xwin --locked`), the Rust target `x86_64-pc-windows-msvc`, and an `lld-link` on `PATH`
(a symlink to `rust-lld` from the Rust toolchain is enough). About 30 GB of disk, 4 vCPUs and 6 GB of RAM for the VM.

## Create the VM (once)

`scripts/windows-vm-setup.sh` downloads the Windows 11 Enterprise evaluation ISO (about 7 GB, valid for 90 days,
from Microsoft's own servers) and the virtio-win drivers ISO, builds a config ISO from `autounattend.xml` and
`setup-taco.ps1`, and starts an unattended install. The install takes about 30 minutes. The VM is called
`taco-win11`, the local user is `taco`, ssh is `ssh -i ~/.ssh/taco-win-vm -p 2223 taco@127.0.0.1`.
The key and the password are generated on the host (`~/.ssh/taco-win-vm`, `~/.ssh/taco-win-vm.pass`) and are not in the repository.

The evaluation licence runs out after 90 days. Re-run the setup with a fresh ISO after `virsh undefine --nvram --tpm taco-win11` to renew it.

## Test a build

`scripts/windows-vm-test.sh` builds `text-area.exe`, starts the VM if it is off, copies the exe, runs it twice
(once with `TACO_SPIKE_TYPE` and `TACO_SPIKE_EXIT_AFTER`, once left open for the screenshot), prints PASS or FAIL
and shuts the VM down again when it started it. The results are in `target/windows-vm/`.

Without a GPU, wgpu uses DirectX 12 on the "Microsoft Basic Render Driver" (WARP). The window title of the spike names the backend.

## Test the tray

`scripts/windows-vm-tray.sh` builds `taco-tray.exe` and `taco-node.exe` (cargo-xwin, static C runtime), makes a group of two (the VM
and the Linux host), forwards the UDP port 2224 of the VM to the host through the QEMU monitor (`hostfwd_add`), starts the tray in
the interactive session, lets `uia-tray.ps1` press its icon (in the overflow flyout if Windows put it there) while the display is
captured, and then announces `git --version` from the host as a build task while the host excludes builds, so the VM is the only
bidder. Results: `tray-menu-*.png`, `tray-uia.txt` (the menu items UI Automation saw), `tray-announce.txt` ("why here" of the
host) and `tray-node.log` (the log of the tray node) in `windows-vm/` of the target folder. Set `HOST_NODE` to an existing Linux
`taco-node` to skip the host build.

## Check the look

`scripts/windows-vm-look.sh [--theme dark] [--scales "100 125"] [--keys] [--no-build]` builds `taco.exe`, runs it as
`C:\taco\look\taco-look.exe` in the interactive session, sets the display scaling of the VM with `set-dpi.ps1` (live, through
`DisplayConfigSetDeviceInfo`), lets `look-shot.ps1` cover the work area of the screen with the window, open `main.rs` and the
terminal (`--keys`) and take a screenshot inside the VM. Results: `look-<theme>-<scale>.png` in `windows-vm/look/` of the target
folder (`--out` changes it). The display is 1280 x 800 device pixels (Microsoft Basic Display Adapter, no other mode), and Windows
allows 125% as the largest scaling at that size, so 150% is not possible in this VM: `apps/taco/examples/screenshot.rs` renders the
same view offscreen at any scale (`... -- out.png folder 853 552 1.5 theme=dark frameless open=src/main.rs`). The VM is shared:
the script holds `~/winvm.lock`, waits while another `taco`, `taco-tray`, `text-area` or `taco-gallery` process is running, leaves
the VM running and sets the scaling back to 100%. Other scripts do not take the lock yet, so a screenshot can still catch a window
of another run; look at it before trusting it.

## Play steps with the keyboard and the pointer

`scripts/windows-vm-shots.sh --steps FILE [--theme dark] [--scale 100] [--no-build] [--out DIR]` builds `taco.exe`, starts it as
`C:\taco\ui\taco-ui.exe` on a small made-up project and plays the steps of FILE with `steps-shot.ps1` in the interactive session:
`keys` (SendKeys text), `type`, `move X,Y`, `click X,Y`, `down` and `up`, `drag X1,Y1 X2,Y2` (the button stays down until `up`),
`wait MS` and `shot NAME`. Coordinates are device pixels of the 1280 x 800 screen; the window covers the work area. It takes
`~/winvm.lock`, waits while another Taco program runs in the VM and copies the pictures and the log of the run to `--out`.
The screenshots of the find field, the submenus and the docking in `docs/look.md` were made this way.
