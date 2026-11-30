#!/usr/bin/env bash
# One-time creation of the Windows test VM for Taco, on a Linux host with libvirt (session mode).
#
#   scripts/windows-vm-setup.sh
#
# What it does: downloads the Windows 11 Enterprise evaluation ISO (90 days, from Microsoft's own
# servers) and the virtio-win drivers ISO (Fedora project), generates an SSH key and a password for
# the VM user, builds a small config ISO with autounattend.xml, and runs virt-install with UEFI,
# an emulated TPM, a 80 GB virtio disk, 4 vCPUs and 6 GB RAM. The install is unattended and takes
# about 20 minutes; the script waits until sshd in the guest answers and leaves the VM running.
#
# Files (override with the environment variables below):
#   $WINVM_DIR/win11-eval.iso, virtio-win.iso, config.iso, taco-win11.qcow2
#   ~/.ssh/taco-win-vm (private key), ~/.ssh/taco-win-vm.pass (password of the local user "taco")
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
dir="${WINVM_DIR:-$HOME/winvm}"
vm="${WINVM_NAME:-taco-win11}"
ssh_port="${WINVM_SSH_PORT:-2223}"
key="${WINVM_KEY:-$HOME/.ssh/taco-win-vm}"
export LIBVIRT_DEFAULT_URI=qemu:///session

mkdir -p "$dir"

if virsh dominfo "$vm" >/dev/null 2>&1; then
    echo "VM $vm already exists; nothing to do (virsh undefine --nvram --tpm $vm to start over)." >&2
    exit 0
fi

# 1. Images. The fwlink is Microsoft's evaluation center link for the Windows 11 Enterprise ISO, en-US.
if [ ! -s "$dir/win11-eval.iso" ]; then
    echo "downloading the Windows 11 Enterprise evaluation ISO (about 7 GB)"
    curl -fL -C - -o "$dir/win11-eval.iso" "https://go.microsoft.com/fwlink/?linkid=2334167"
fi
if [ ! -s "$dir/virtio-win.iso" ]; then
    curl -fL -o "$dir/virtio-win.iso" \
        "https://fedorapeople.org/groups/virt/virtio-win/direct-downloads/stable-virtio/virtio-win.iso"
fi

# 2. Key and password.
[ -f "$key" ] || ssh-keygen -q -t ed25519 -N "" -C taco-win-vm -f "$key"
if [ ! -f "$key.pass" ]; then
    (umask 077; head -c 18 /dev/urandom | base64 | tr -d '/+=' | cut -c1-20 > "$key.pass")
fi
pass="$(cat "$key.pass")"
pub="$(cat "$key.pub")"

# 3. Config ISO with the unattended answer file and the first-logon script.
cfg="$(mktemp -d)"
trap 'rm -rf "$cfg"' EXIT
sed "s|@TACO_PASSWORD@|$pass|g" "$here/windows-vm/autounattend.xml" > "$cfg/autounattend.xml"
sed "s|@TACO_PUBKEY@|$pub|g" "$here/windows-vm/setup-taco.ps1" > "$cfg/setup-taco.ps1"
xorriso -as mkisofs -quiet -o "$dir/config.iso" -V CONFIG -J -r "$cfg"

# 4. The VM. QEMU user-mode networking (slirp), guest port 22 forwarded to 127.0.0.1:$ssh_port.
virt-install --connect qemu:///session --name "$vm" --osinfo win11 \
    --vcpus 4 --memory 6144 --cpu host-passthrough \
    --machine q35 --boot uefi \
    --tpm backend.type=emulator,backend.version=2.0,model=tpm-crb \
    --disk path="$dir/$vm.qcow2",size=80,format=qcow2,bus=virtio,boot.order=1 \
    --disk path="$dir/win11-eval.iso",device=cdrom,bus=sata,boot.order=2 \
    --disk path="$dir/virtio-win.iso",device=cdrom,bus=sata \
    --disk path="$dir/config.iso",device=cdrom,bus=sata \
    --network none \
    --qemu-commandline="-netdev user,id=hn0,hostfwd=tcp:127.0.0.1:$ssh_port-:22 -device virtio-net-pci,bus=pcie.0,addr=0x12,netdev=hn0,mac=52:54:00:84:ee:ae" \
    --graphics vnc,listen=127.0.0.1 --video vga \
    --noautoconsole 2>&1 | tail -3 || true

# "Press any key to boot from CD": send keys for a minute.
for _ in $(seq 1 30); do
    virsh send-key "$vm" KEY_SPACE >/dev/null 2>&1 || true
    sleep 2
done

echo "installing; waiting for sshd on 127.0.0.1:$ssh_port (up to 60 minutes)"
for _ in $(seq 1 360); do
    if ssh -i "$key" -p "$ssh_port" -o BatchMode=yes -o ConnectTimeout=5 -o StrictHostKeyChecking=no \
        -o UserKnownHostsFile=/dev/null taco@127.0.0.1 'exit 0' 2>/dev/null; then
        echo "the VM answers over ssh"
        break
    fi
    sleep 10
done
