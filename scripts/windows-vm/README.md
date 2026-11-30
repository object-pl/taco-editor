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
