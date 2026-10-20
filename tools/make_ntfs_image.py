#!/usr/bin/env python3
"""Builds an NTFS test image with ntfs-3g and writes ground truth JSON.

Usage: make_ntfs_image.py <image> <truth.json> [scale]
"""
import json, os, random, subprocess, sys, time

img, truth_path = sys.argv[1], sys.argv[2]
scale = int(sys.argv[3]) if len(sys.argv) > 3 else 1
mnt = "/mnt/ntfs_strata"
random.seed(42)

subprocess.run(["umount", mnt], stderr=subprocess.DEVNULL)
if os.path.exists(img):
    os.remove(img)
size_mb = 1024 * max(1, scale)
subprocess.check_call(["truncate", "-s", f"{size_mb}M", img])
subprocess.check_call(["mkntfs", "-F", "-Q", "-q", "-c", "4096", "-L", "TEST", img],
                      stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
os.makedirs(mnt, exist_ok=True)
subprocess.check_call(["ntfs-3g", "-o", "streams_interface=windows,compression,big_writes", img, mnt])

def w(path, n):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "wb") as f:
        f.write(os.urandom(min(n, 1 << 16)) * (n // (1 << 16)) + os.urandom(n % (1 << 16)))

t0 = time.time()
# 1. Many small files in a nested tree
nfiles = 0
for d in range(40 * scale):
    base = f"{mnt}/proj{d:03d}/src/mod{d % 7}"
    for i in range(120):
        sz = random.choice([0, 10, 300, 700, 900, 1500, 4096, 9000, 20000])
        w(f"{base}/file_{i:04d}.py", sz)
        nfiles += 1
    os.makedirs(f"{mnt}/proj{d:03d}/node_modules/.bin", exist_ok=True)
    for i in range(30):
        w(f"{mnt}/proj{d:03d}/node_modules/pkg{i}/index.js", random.randint(100, 5000))
# 2. Large files
w(f"{mnt}/media/video.mp4", 25 * 1024 * 1024)
w(f"{mnt}/media/photo.JPG", 3 * 1024 * 1024 + 17)
# 3. Sparse file: 512 MB logical, few KB written
with open(f"{mnt}/media/sparse.vhdx", "wb") as f:
    f.truncate(512 * 1024 * 1024)
    f.seek(100 * 1024 * 1024)
    f.write(b"x" * 8192)
# 4. Compressed directory
os.makedirs(f"{mnt}/compressed", exist_ok=True)
os.setxattr(f"{mnt}/compressed", "system.ntfs_attrib_be", (0x00000810).to_bytes(4, "big"))
with open(f"{mnt}/compressed/text.log", "wb") as f:
    f.write(b"hello world, very compressible text\n" * 200000)
# 5. Hard links
w(f"{mnt}/links/original.bin", 2 * 1024 * 1024)
os.makedirs(f"{mnt}/links/other", exist_ok=True)
os.link(f"{mnt}/links/original.bin", f"{mnt}/links/other/hardlink.bin")
os.link(f"{mnt}/links/original.bin", f"{mnt}/links/hardlink2.bin")
# many links to force attribute list on names
w(f"{mnt}/manylinks/target.dat", 300000)
for i in range(60):
    os.link(f"{mnt}/manylinks/target.dat", f"{mnt}/manylinks/link_with_a_fairly_long_name_{i:03d}.dat")
# 6. Alternate data streams
w(f"{mnt}/ads/file.txt", 1234)
with open(f"{mnt}/ads/file.txt:Zone.Identifier", "wb") as f:
    f.write(b"[ZoneTransfer]\nZoneId=3\n")
with open(f"{mnt}/ads/file.txt:big", "wb") as f:
    f.write(os.urandom(200000))
# 7. Unicode and long names
w(f"{mnt}/unicode/Größe_日本語_файл_😀.txt", 4321)
w(f"{mnt}/unicode/" + "L" * 240 + ".txt", 99)
# 8. Deep path
p = f"{mnt}/deep"
for i in range(30):
    p += f"/level{i}"
w(p + "/leaf.txt", 777)
# 9. Big directory
for i in range(4000):
    w(f"{mnt}/bigdir/entry_{i:05d}.tmp", 50)
# 10. Deleted files (free records)
for i in range(500):
    w(f"{mnt}/deleted/gone_{i}.bin", 100)
for i in range(500):
    os.remove(f"{mnt}/deleted/gone_{i}.bin")
# 11. Symlink
os.symlink("../media/video.mp4", f"{mnt}/links/sym.mp4")
# 12. Fragmented file: fill with 256K chunks, delete every other, write big file
for i in range(400):
    w(f"{mnt}/frag/fill_{i:04d}", 256 * 1024)
for i in range(0, 400, 2):
    os.remove(f"{mnt}/frag/fill_{i:04d}")
with open(f"{mnt}/frag/fragmented.bin", "wb") as f:
    for i in range(160):
        f.write(os.urandom(256 * 1024))
        f.flush()
        os.fsync(f.fileno())
gen_s = time.time() - t0

# Ground truth
truth = {}
for root, dirs, files in os.walk(mnt):
    for name in dirs + files:
        full = os.path.join(root, name)
        rel = os.path.relpath(full, mnt).replace("/", "\\")
        st = os.lstat(full)
        isdir = os.path.isdir(full) and not os.path.islink(full)
        truth[rel] = {"dir": isdir, "size": 0 if isdir else st.st_size, "nlink": st.st_nlink,
                      "blocks": st.st_blocks * 512, "symlink": os.path.islink(full)}
subprocess.check_call(["umount", mnt])
json.dump(truth, open(truth_path, "w"))
print(f"entries={len(truth)} gen={gen_s:.1f}s")
