#!/usr/bin/env bash
# Checks the disk image readers against images made by other tools.
#
# Builds disks the way real ones are laid out (GPT with an EFI partition and
# NTFS volumes, MBR with ext4 in a logical partition, ext4 on the whole disk
# as WSL has it), converts each with qemu-img into every image format Strata
# reads, and checks that
#   - every image holds the same bytes as the disk it was made from,
#   - every image scans to the same tree as that disk,
#   - the NTFS volume inside holds what ntfs-3g listed when it filled it.
#
# Usage: bash tools/disk_images.sh [work folder]      (default: target/disk-images)
# Needs root (ntfs-3g mounts the volume it fills) and: ntfs-3g, e2fsprogs,
# util-linux (mkswap, sfdisk), gdisk (sgdisk), qemu-utils (qemu-img, qemu-io).
# IMAGE_CHECK names an image_check that is built already (where root has no cargo).
set -euo pipefail
cd "$(dirname "$0")/.."
out=${1:-target/disk-images}
mkdir -p "$out"
rm -rf "${out:?}"/*

check=${IMAGE_CHECK:-}
if [ -z "$check" ]; then
    cargo build --release -p strata-core --example image_check
    check=$PWD/target/release/examples/image_check
fi
tools=$PWD/tools
cd "$out"

step() { printf '\n== %s\n' "$*"; }

step "volumes"
python3 "$tools/make_ntfs_image.py" ntfs.img truth.json 1 >/dev/null
truncate -s 64M recovery.img
mkntfs -F -Q -q -L Recovery recovery.img >/dev/null
python3 - <<'EOF'
import os
def w(p, n):
    os.makedirs(os.path.dirname(p), exist_ok=True)
    with open(p, "wb") as f:
        f.write(bytes((i * 31 + n) & 255 for i in range(n)))
for d in range(12):
    for i in range(150):
        w(f"root/home/user{d}/project/src/file_{i:04d}.c", (i * 37) % 9000)
    w(f"root/home/user{d}/.cache/blob.bin", 400_000 + d)
w("root/var/log/syslog", 250_000)
os.link("root/var/log/syslog", "root/var/log/syslog.1")
os.symlink("../var/log", "root/home/logs")
w("root/etc/hostname", 7)
for i in range(40):
    w(f"boot/vmlinuz-{i}", 100_000 + i)
EOF
mkfs.ext4 -q -F -L rootfs -d root root.img 256M
mkfs.ext4 -q -F -L boot -b 1024 -d boot boot.img 64M
truncate -s 32M swap.img
mkswap swap.img >/dev/null

step "disks"
put() { dd if="$1" of="$2" bs=1M seek="$3" conv=notrunc,sparse status=none; }
# a FAT volume as far as its signatures go: enough to be listed as one
fat() { printf 'FAT32   ' | dd of="$1" bs=1 seek=$((($2 << 20) + 82)) conv=notrunc status=none; printf '\x55\xaa' | dd of="$1" bs=1 seek=$((($2 << 20) + 510)) conv=notrunc status=none; }

# a Windows disk: EFI, reserved, the system volume, recovery
truncate -s 1138M win.raw
sgdisk -n 1:2048:67583 -t 1:ef00 -n 2:67584:100351 -t 2:0c01 -n 3:100352:2197503 -t 3:0700 -n 4:2197504:2328575 -t 4:2700 win.raw >/dev/null
fat win.raw 1
put ntfs.img win.raw 49
put recovery.img win.raw 1073

# a data disk: EFI and one volume
truncate -s 1074M single.raw
sgdisk -n 1:2048:67583 -t 1:ef00 -n 2:100352:2197503 -t 2:0700 single.raw >/dev/null
fat single.raw 1
put ntfs.img single.raw 49

# a Linux disk with an old-style table: /boot, swap, and / in a logical partition
truncate -s 355M linux.raw
sfdisk -q linux.raw <<'EOF'
label: dos
start=2048, size=131072, type=83
start=133120, size=65536, type=82
start=198656, size=528384, type=5
start=200704, size=524288, type=83
EOF
put boot.img linux.raw 1
put swap.img linux.raw 65
put root.img linux.raw 98

# ext4 on the whole disk, as a WSL distro's disk is
cp --sparse=always root.img wsl.raw

step "images"
for d in win single linux wsl; do
    qemu-img convert -f raw -O vhdx "$d.raw" "$d.vhdx"
    qemu-img convert -f raw -O vhdx -o subformat=fixed "$d.raw" "$d-fixed.vhdx"
    for sub in monolithicSparse streamOptimized twoGbMaxExtentSparse monolithicFlat twoGbMaxExtentFlat; do
        qemu-img convert -f raw -O vmdk -o subformat=$sub "$d.raw" "$d-$sub.vmdk"
    done
    # a snapshot that changed nothing yet
    qemu-img create -q -f vmdk -b "$d-monolithicSparse.vmdk" -F vmdk "$d-snapshot.vmdk"
done
# snapshots that did change something, two deep; what QEMU reads through them is the reference
qemu-img create -q -f vmdk -b win-monolithicSparse.vmdk -F vmdk chain1.vmdk
qemu-io -c "write -P 0x41 1000 70000" -c "write -P 0x42 100M 3M" chain1.vmdk >/dev/null
qemu-img create -q -f vmdk -o subformat=twoGbMaxExtentSparse -b chain1.vmdk -F vmdk chain2.vmdk
qemu-io -c "write -P 0x43 30000 100" -c "write -z 101M 1M" -c "write -P 0x44 900M 123456" chain2.vmdk >/dev/null
qemu-img convert -f vmdk -O raw chain2.vmdk chain2.raw

step "the same bytes"
for d in win single linux wsl; do
    for f in "$d.vhdx" "$d-fixed.vhdx" "$d"-*.vmdk; do
        "$check" same "$f" "$d.raw"
    done
done
"$check" same chain2.vmdk chain2.raw
# one piece of a split disk opens the whole disk
"$check" same win-twoGbMaxExtentSparse-s001.vmdk win.raw
"$check" same win-monolithicFlat-flat.vmdk win.raw

step "the same tree"
for d in win single linux wsl; do
    "$check" tree "$d.raw" "$d.vhdx" "$d-fixed.vhdx" "$d"-monolithicSparse.vmdk "$d"-streamOptimized.vmdk "$d"-twoGbMaxExtentSparse.vmdk "$d"-monolithicFlat.vmdk "$d"-twoGbMaxExtentFlat.vmdk "$d"-snapshot.vmdk
done

step "what ntfs-3g listed"
"$check" truth win.vhdx truth.json "Partition 3 · TEST (NTFS)"
"$check" truth single-streamOptimized.vmdk truth.json

step "what the scans show"
for f in win.vhdx single.vhdx linux-streamOptimized.vmdk wsl.vhdx; do
    "$check" ls "$f"
done
echo
echo "all checks passed"
