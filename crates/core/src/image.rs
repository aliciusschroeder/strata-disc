//! A virtual disk image scanned in place: the disk, its partitions and the
//! file systems on them, as one tree. The image is only read: nothing is
//! mounted, no administrator rights are needed.
//!
//! An image with one volume Strata reads shows that volume's folders at its
//! root; with several, each volume is a folder ("Partition 3 (NTFS)").
//! Partitions that are not read (an EFI partition, an encrypted one) are
//! listed with their size, so the tree adds up to the disk.

use crate::diag::ScanDiag;
use crate::ext4;
use crate::ntfs;
use crate::tree::{flags, ScanMethod, Tree, TreeBuilder, TreeInfo, NONE};
use crate::vdisk::part::{self, Fs, Part, Scheme};
use crate::vdisk::{self, unsupported, Disk, Error, Slice};
use crate::walk::{self, Progress};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

/// Extensions of the images `scan` reads, lowercase.
pub const EXTENSIONS: [&str; 3] = ["vhdx", "avhdx", "vmdk"];

/// Whether `path` is named like an image `scan` reads.
pub fn is_image_name(path: &str) -> bool {
    let name = vdisk::base_name(path).to_ascii_lowercase();
    EXTENSIONS.iter().any(|e| name.strip_suffix(e).is_some_and(|stem| stem.len() > 1 && stem.ends_with('.')))
}

pub struct Scanned {
    pub tree: Tree,
    /// Every file the disk was read from: the image, then extents and parents.
    pub files: Vec<PathBuf>,
}

/// One volume of the disk and what became of it.
struct Volume {
    part: Option<Part>,
    len: u64,
    fs: Fs,
    /// Its tree and its (total, free) bytes when it was read.
    read: Option<(TreeBuilder, u64, Option<u64>)>,
    label: String,
    damaged: bool,
}

impl Volume {
    /// "Partition 3 · Windows (NTFS)", "Partition 1 · EFI system partition (FAT, not read)".
    fn name(&self) -> String {
        let clean = |s: &str| s.chars().map(|c| if matches!(c, '\\' | '/') || c.is_control() { '_' } else { c }).collect::<String>().trim().to_string();
        let mut s = match &self.part {
            Some(p) => format!("Partition {}", p.number),
            None => "Volume".to_string(),
        };
        let purpose = self.part.as_ref().map_or("", |p| p.purpose);
        let label = clean(&self.label);
        // a read volume goes by its own name, one that is not by what the table says it is for
        let detail = if self.read.is_some() && !label.is_empty() {
            label
        } else if self.read.is_none() {
            purpose.to_string()
        } else {
            String::new()
        };
        if !detail.is_empty() {
            s.push_str(&format!(" \u{b7} {detail}"));
        }
        let fs = if self.fs == Fs::Unknown { "unknown file system" } else { self.fs.name() };
        s.push_str(&match (&self.read, self.damaged) {
            (Some(_), _) => format!(" ({fs})"),
            (None, true) => format!(" ({fs}, damaged, not read)"),
            (None, false) => format!(" ({fs}, not read)"),
        });
        s
    }
}

/// Scans the image file at `path`.
pub fn scan(path: &Path, prog: &Progress) -> Result<Scanned, Error> {
    let t0 = std::time::Instant::now();
    let image = vdisk::open(path)?;
    let label = vdisk::base_name(&path.to_string_lossy()).to_string();
    let source = format!("{}, {}", image.format, image.kind);
    let mut tree = scan_disk(&*image.disk, &label, &path.to_string_lossy(), &source, prog).map_err(|e| match e {
        Error::Io(p, e) if p.as_os_str().is_empty() => Error::Io(path.to_path_buf(), e),
        e => e,
    })?;
    tree.info.scan_ms = t0.elapsed().as_millis() as u64;
    Ok(Scanned { tree, files: image.files })
}

/// Scans what is on `disk`. `label` names the root, `root_path` is where the
/// image is, `source` says what kind of image it is ("VHDX, dynamic").
pub fn scan_disk(disk: &dyn Disk, label: &str, root_path: &str, source: &str, prog: &Progress) -> Result<Tree, Error> {
    let io = |e| Error::Io(PathBuf::new(), e);
    let (scheme, parts) = part::partitions(disk).map_err(io)?;
    let places: Vec<(Option<Part>, u64, u64)> =
        if scheme == Scheme::None { vec![(None, 0, disk.size())] } else { parts.into_iter().map(|p| (Some(p.clone()), p.start, p.len)).collect() };
    let cancelled = || Error::Io(PathBuf::new(), std::io::Error::new(std::io::ErrorKind::Interrupted, "cancelled"));
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
    let (mut records, mut bytes_read, mut serial) = (0u64, 0u64, 0u64);
    let mut diag = ScanDiag::default();
    let mut volumes = Vec::new();
    for (i, (part, start, len)) in places.into_iter().enumerate() {
        let vol = Slice { disk, start, len };
        let fs = part::detect(&vol).map_err(io)?;
        let mut v = Volume { part, len, fs, read: None, label: String::new(), damaged: false };
        // each volume shows its own progress
        prog.total.store(0, Ordering::Relaxed);
        prog.done.store(0, Ordering::Relaxed);
        let name = v.name();
        match fs {
            // a file table larger than its volume is no file table: the boot sector or `$MFT` is damaged
            Fs::Ntfs if !ntfs::read_layout(&vol).is_ok_and(|l| l.total_records < u32::MAX as u64 && l.mft_bytes() <= len) => v.damaged = true,
            Fs::Ntfs => match ntfs::scan(&vol, &name, prog, 4, threads) {
                Ok(s) => {
                    let facts = ntfs::volume_facts(&vol).unwrap_or_default();
                    records += s.records;
                    bytes_read += s.bytes_read;
                    serial = s.serial;
                    diag.mft.get_or_insert_default().add(s.counts);
                    v.label = facts.label;
                    v.read = Some((s.builder, s.total_bytes, facts.free_bytes));
                }
                Err(e) if e.cancelled() => return Err(cancelled()),
                Err(_) => {
                    // the scan stops its own readers through the cancel flag
                    prog.cancel.store(false, Ordering::Relaxed);
                    v.damaged = true;
                }
            },
            Fs::Ext => match ext4::scan(&vol, &name, prog, walk::default_threads()) {
                Ok(s) => {
                    records += s.builder.nodes.len() as u64;
                    v.label = s.label;
                    v.read = Some((s.builder, s.total_bytes, Some(s.free_bytes)));
                }
                Err(_) => v.damaged = true,
            },
            _ => {}
        }
        if prog.cancelled() {
            return Err(cancelled());
        }
        diag.unread.extend(prog.take_unread(&v.name()));
        // hard links are told apart by numbers that repeat from volume to volume
        if let Some((b, ..)) = &mut v.read {
            for k in &mut b.link_keys {
                k.1 ^= (i as u64 + 1) << 40;
            }
        }
        volumes.push(v);
    }
    prog.total.store(0, Ordering::Relaxed);

    let (mut read, others): (Vec<Volume>, Vec<Volume>) = volumes.into_iter().partition(|v| v.read.is_some());
    if read.is_empty() {
        return Err(nothing_read(scheme, &others));
    }
    let linux = read.iter().all(|v| v.fs == Fs::Ext);
    let mut info = TreeInfo {
        label: label.to_string(),
        root_path: root_path.to_string(),
        method: ScanMethod::Image,
        source: match scheme {
            Scheme::None => source.to_string(),
            Scheme::Mbr => format!("{source}, MBR"),
            Scheme::Gpt => format!("{source}, GPT"),
        },
        total_bytes: disk.size(),
        records,
        bytes_read,
        errors: prog.errors.load(Ordering::Relaxed),
        scanned_at: crate::fmt::now_secs(),
        diag,
        ..Default::default()
    };
    // what is added once the tree is built: per volume folder (None: the root), the space it accounts for
    let mut space: Vec<(Option<String>, Fs, u64, Option<u64>)> = Vec::new();
    let mut builder;
    if read.len() == 1 {
        // the one volume is the tree
        let v = read.pop().unwrap();
        let (mut b, total, free) = v.read.unwrap();
        let (off, len) = b.push_name(label);
        let root = &mut b.nodes[b.root as usize];
        (root.name_off, root.name_len) = (off, len);
        info.fs = v.fs.name().to_string();
        info.linux = linux;
        info.serial = serial;
        space.push((None, v.fs, total, free));
        builder = b;
    } else {
        builder = TreeBuilder::new(!linux);
        let root = builder.push(NONE, label, flags::DIR | flags::FS_ROOT, 0, 0, 0);
        builder.root = root;
        for mut v in read {
            let name = v.name();
            let (b, total, free) = v.read.take().unwrap();
            let r = builder.adopt(root, b, &name);
            // a folder like any other in this tree: its paths go on below it
            builder.nodes[r as usize].flags &= !flags::FS_ROOT;
            space.push((Some(name), v.fs, total, free));
        }
    }
    let unread: Vec<(String, u64)> = others.iter().filter(|v| v.fs != Fs::Empty).map(|v| (v.name(), v.len)).collect();
    let mut tree = builder.finalize(info);
    for (folder, fs, total, free) in space {
        let Some(at) = folder.map_or(Some(tree.root), |f| tree.find_child_exact(tree.root, &f)) else { continue };
        let Some(free) = free else { continue };
        let used = total.saturating_sub(free);
        let counted = tree.node(at).alloc;
        let gap = used.saturating_sub(counted);
        if fs == Fs::Ext {
            // inode tables, the journal, reserved blocks
            if gap > 0 {
                tree.add_virtual_child(at, "Filesystem metadata & reserved", flags::META, 0, gap);
            }
        } else if gap > (256 << 20) && gap * 100 > used {
            tree.add_virtual_child(at, "Unaccounted space", flags::UNACCOUNTED, 0, gap);
        }
        if free > 0 {
            tree.add_virtual_child(at, "Free space", flags::FREE, 0, free);
        }
        tree.info.free_bytes = tree.info.free_bytes.saturating_add(free);
    }
    for (name, len) in unread {
        tree.add_virtual_child(tree.root, &name, flags::UNACCOUNTED, 0, len);
    }
    Ok(tree)
}

/// The tree of a WSL distro's disk read from inside the running distro (its
/// file is in use then), in the shape `scan` gives a disk with one volume.
/// `b` and `info` are what the helper sent, `path` is the image file.
pub fn from_helper(mut b: TreeBuilder, info: &crate::codec::HelperInfo, path: &str, distro: &str) -> Tree {
    let label = vdisk::base_name(path);
    if (b.root as usize) < b.nodes.len() {
        let (off, len) = b.push_name(label);
        let root = &mut b.nodes[b.root as usize];
        (root.name_off, root.name_len) = (off, len);
        root.flags |= flags::FS_ROOT | flags::DIR;
    }
    let mut tree = b.finalize(TreeInfo {
        label: label.to_string(),
        root_path: path.to_string(),
        fs: info.fs_type.clone(),
        method: ScanMethod::Image,
        source: format!("read inside WSL distro {distro}, which is running"),
        total_bytes: info.total_bytes,
        free_bytes: info.free_bytes,
        scan_ms: info.scan_ms,
        records: info.nodes,
        errors: info.errors,
        scanned_at: crate::fmt::now_secs(),
        linux: true,
        diag: ScanDiag { unread: info.unread.clone(), ..Default::default() },
        ..Default::default()
    });
    let used = info.used_bytes.max(tree.used());
    let meta = used - tree.used();
    if meta > 0 {
        tree.add_virtual_child(tree.root, "Filesystem metadata & reserved", flags::META, 0, meta);
    }
    if info.free_bytes > 0 {
        tree.add_virtual_child(tree.root, "Free space", flags::FREE, 0, info.free_bytes);
    }
    tree
}

/// Why none of the disk's volumes could be read, naming what is there.
fn nothing_read(scheme: Scheme, volumes: &[Volume]) -> Error {
    let dynamic = volumes.iter().any(|v| v.part.as_ref().is_some_and(|p| p.purpose == part::DYNAMIC || p.purpose == part::POOL));
    if dynamic {
        return unsupported("the image is a Windows dynamic disk or part of a storage pool: its volumes span partitions and are not read yet");
    }
    if let [v] = volumes {
        if scheme == Scheme::None {
            return unsupported(match (v.fs, v.damaged) {
                (Fs::Empty, _) => "the disk in this image is empty: it has no partitions and no file system".to_string(),
                (Fs::Unknown, _) => "no partitions and no file system Strata knows on the disk in this image".to_string(),
                (Fs::BitLocker | Fs::Luks, _) => format!("the disk in this image is {}: Strata cannot look inside", v.fs.name()),
                (fs, true) => format!("the {} file system in this image is damaged and could not be read", fs.name()),
                (fs, false) => format!("the disk in this image holds {}, which Strata does not read yet (NTFS and ext4 are)", fs.name()),
            });
        }
    }
    let found: Vec<String> = volumes
        .iter()
        .filter(|v| v.fs != Fs::Empty)
        .map(|v| {
            let fs = if v.fs == Fs::Unknown { "an unknown file system" } else { v.fs.name() };
            let n = v.part.as_ref().map_or(0, |p| p.number);
            format!("partition {n} is {fs}{}", if v.damaged { " (damaged)" } else { "" })
        })
        .collect();
    unsupported(if found.is_empty() {
        "the disk in this image has partitions, but none of them holds a file system".to_string()
    } else {
        format!("nothing in this image that Strata reads (NTFS, ext4): {}", found.join(", "))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_names() {
        for n in ["C:\\VMs\\win11.vhdx", "disk.VMDK", "/vm/a.b.avhdx", "x.vhdx\\", "\\\\nas\\vm\\d-flat.vmdk"] {
            assert!(is_image_name(n), "{n}");
        }
        for n in ["C:\\VMs\\win11.vhd", "vhdx", ".vhdx", "C:\\vmdk", "a.vhdx.bak", "C:\\a.vmdk\\inside.txt", ""] {
            assert!(!is_image_name(n), "{n}");
        }
    }

    #[test]
    fn a_running_distro_read_from_inside_has_the_shape_of_an_image() {
        let mut b = TreeBuilder::new(false);
        let root = b.push(NONE, "/", flags::DIR, 0, 0, 0);
        b.root = root;
        let home = b.push(root, "home", flags::DIR, 0, 4096, 0);
        b.push(home, "a.bin", 0, 1000, 4096, 5);
        let info = crate::codec::HelperInfo { fs_type: "ext4".into(), total_bytes: 1 << 30, free_bytes: 900 << 20, used_bytes: 100 << 20, nodes: 3, ..Default::default() };
        let t = from_helper(b, &info, "C:\\wsl\\ext4.vhdx", "Ubuntu");
        assert_eq!((t.info.method, t.info.linux, t.info.label.as_str(), t.name(t.root)), (ScanMethod::Image, true, "ext4.vhdx", "ext4.vhdx"));
        assert!(t.info.source.contains("Ubuntu"));
        let names: Vec<&str> = t.children(t.root).iter().map(|&c| t.name(c)).collect();
        assert_eq!(names, ["Free space", "Filesystem metadata & reserved", "home"]);
        assert_eq!(t.used(), 100 << 20);
        assert_eq!(t.path(t.resolve_from(t.root, &["home", "a.bin"]).unwrap()), "C:\\wsl\\ext4.vhdx/home/a.bin");
        assert!(!t.rescannable(home));
    }

    fn vol(number: u32, purpose: &'static str, fs: Fs, read: bool, label: &str, damaged: bool) -> Volume {
        Volume {
            part: (number > 0).then(|| Part { number, start: 0, len: 1, purpose, name: String::new() }),
            len: 1,
            fs,
            read: read.then(|| (TreeBuilder::new(true), 1, None)),
            label: label.into(),
            damaged,
        }
    }

    #[test]
    fn volumes_are_named_by_what_they_are() {
        assert_eq!(vol(3, "Basic data partition", Fs::Ntfs, true, "", false).name(), "Partition 3 (NTFS)");
        assert_eq!(vol(4, "Windows recovery partition", Fs::Ntfs, true, "Recovery/1", false).name(), "Partition 4 \u{b7} Recovery_1 (NTFS)");
        assert_eq!(vol(1, "EFI system partition", Fs::Fat, false, "", false).name(), "Partition 1 \u{b7} EFI system partition (FAT, not read)");
        assert_eq!(vol(2, "", Fs::Unknown, false, "", false).name(), "Partition 2 (unknown file system, not read)");
        assert_eq!(vol(2, "Basic data partition", Fs::Ntfs, false, "", true).name(), "Partition 2 \u{b7} Basic data partition (NTFS, damaged, not read)");
        assert_eq!(vol(0, "", Fs::Ext, true, "rootfs", false).name(), "Volume \u{b7} rootfs (ext4)");
    }

    #[test]
    fn an_image_with_nothing_to_read_says_what_it_holds() {
        let msg = |scheme, v: &[Volume]| nothing_read(scheme, v).to_string();
        assert!(msg(Scheme::None, &[vol(0, "", Fs::Empty, false, "", false)]).contains("empty"));
        assert!(msg(Scheme::None, &[vol(0, "", Fs::BitLocker, false, "", false)]).contains("BitLocker"));
        assert!(msg(Scheme::None, &[vol(0, "", Fs::Xfs, false, "", false)]).contains("XFS"));
        assert!(msg(Scheme::None, &[vol(0, "", Fs::Ntfs, false, "", true)]).contains("damaged"));
        let m =
            msg(Scheme::Gpt, &[vol(1, "EFI system partition", Fs::Fat, false, "", false), vol(2, "", Fs::Empty, false, "", false), vol(3, "Linux LVM", Fs::Lvm, false, "", false)]);
        assert!(m.contains("partition 1 is FAT, partition 3 is LVM") && !m.contains("partition 2"), "{m}");
        assert!(msg(Scheme::Gpt, &[vol(1, part::DYNAMIC, Fs::Unknown, false, "", false)]).contains("dynamic disk"));
        assert!(msg(Scheme::Mbr, &[vol(1, "", Fs::Empty, false, "", false)]).contains("none of them"));
    }
}

/// Whole scans, on volumes made by mkfs.ext4 (skipped where it is not installed).
#[cfg(all(test, unix))]
mod scan_tests {
    use super::*;
    use crate::vdisk::part::tests::{gpt_disk, raw};
    use crate::vdisk::vhdx::tests::{build, temp_dir, Spec};
    use std::process::Command;

    const MB: usize = 1 << 20;

    /// An ext4 volume of `mb` MiB holding `files` (path, size) and a hard link `linked` to the first.
    fn ext_volume(dir: &Path, name: &str, mb: usize, files: &[(&str, usize)]) -> Option<Vec<u8>> {
        let src = dir.join(format!("{name}-src"));
        for (p, n) in files {
            let p = src.join(p);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, vec![0x61u8; *n]).unwrap();
        }
        std::fs::hard_link(src.join(files[0].0), src.join("linked")).unwrap();
        let img = dir.join(format!("{name}.img"));
        let made = Command::new("mkfs.ext4").args(["-q", "-F", "-L", name, "-d"]).arg(&src).arg(&img).arg(format!("{mb}M")).output().ok()?;
        assert!(made.status.success(), "{}", String::from_utf8_lossy(&made.stderr));
        Some(std::fs::read(&img).unwrap())
    }

    fn names(t: &Tree, at: u32) -> Vec<String> {
        let mut v: Vec<String> = t.children(at).iter().map(|&c| t.name(c).to_string()).collect();
        v.sort();
        v
    }

    #[test]
    fn a_disk_with_several_volumes_and_one_with_a_single_volume() {
        let dir = temp_dir("image-scan");
        let (Some(a), Some(b)) =
            (ext_volume(&dir, "boot", 8, &[("vmlinuz", 300_000), ("grub/grub.cfg", 900)]), ext_volume(&dir, "rootfs", 16, &[("etc/hostname", 5), ("home/sam/.profile", 807)]))
        else {
            eprintln!("skipped: no mkfs.ext4 here");
            return;
        };
        // partitions: FAT (by its signatures), empty, the two volumes, one of a kind not known
        let (linux, efi) = (
            [0xAF, 0x3D, 0xC6, 0x0F, 0x83, 0x84, 0x72, 0x47, 0x8E, 0x79, 0x3D, 0x69, 0xD8, 0x47, 0x7D, 0xE4],
            [0x28, 0x73, 0x2A, 0xC1, 0x1F, 0xF8, 0xD2, 0x11, 0xBA, 0x4B, 0x00, 0xA0, 0xC9, 0x3E, 0xC9, 0x3B],
        );
        let s = |mb: usize| (mb * MB / 512) as u64;
        let mut d = gpt_disk(
            s(40),
            512,
            &[(efi, s(1), s(3) - 1, "EFI"), (linux, s(3), s(4) - 1, ""), (linux, s(4), s(12) - 1, ""), (linux, s(12), s(28) - 1, ""), (linux, s(28), s(30) - 1, "")],
        );
        d[MB + 0x52..MB + 0x57].copy_from_slice(b"FAT32");
        d[MB + 510..MB + 512].copy_from_slice(&[0x55, 0xAA]);
        d[4 * MB..12 * MB].copy_from_slice(&a);
        d[12 * MB..28 * MB].copy_from_slice(&b);
        d[28 * MB + 100] = 0x77;
        let t = scan_disk(&raw(d), "disk.vmdk", "C:\\VMs\\disk.vmdk", "VMDK, monolithicSparse", &Progress::default()).unwrap();
        assert_eq!((t.info.method, t.info.source.as_str(), t.info.fs.as_str(), t.info.total_bytes), (ScanMethod::Image, "VMDK, monolithicSparse, GPT", "", 40 * MB as u64));
        assert_eq!(
            names(&t, t.root),
            [
                "Partition 1 \u{b7} EFI system partition (FAT, not read)",
                "Partition 3 \u{b7} boot (ext4)",
                "Partition 4 \u{b7} rootfs (ext4)",
                "Partition 5 \u{b7} Linux partition (unknown file system, not read)"
            ]
        );
        let boot = t.find_child_exact(t.root, "Partition 3 \u{b7} boot (ext4)").unwrap();
        assert_eq!(names(&t, boot), ["Filesystem metadata & reserved", "Free space", "grub", "linked", "lost+found", "vmlinuz"]);
        assert_eq!(t.path(t.resolve_from(boot, &["grub", "grub.cfg"]).unwrap()), "C:\\VMs\\disk.vmdk\\Partition 3 \u{b7} boot (ext4)\\grub\\grub.cfg");
        // the linked files of one volume are one file; those of the other volume (same inode numbers) another
        let root = t.find_child_exact(t.root, "Partition 4 \u{b7} rootfs (ext4)").unwrap();
        let link = |at: u32, n: &str| t.node(t.find_child_exact(at, n).unwrap());
        assert!(link(boot, "linked").flags & flags::HARDLINK != 0 && link(root, "linked").flags & flags::HARDLINK != 0);
        assert_eq!(t.links.len(), 4);
        assert_eq!(t.node(boot).files, 3);
        // every volume adds up: files and metadata are what is not free, and the partitions not read count in full
        let free = |at: u32| link(at, "Free space").alloc;
        assert_eq!(t.node(boot).alloc + free(boot), 8 * MB as u64);
        assert_eq!(t.node(root).alloc + free(root), 16 * MB as u64);
        assert_eq!(t.info.free_bytes, free(boot) + free(root));
        assert_eq!(t.used(), t.node(boot).alloc + t.node(root).alloc + 4 * MB as u64);
        assert!(!t.rescannable(t.resolve_from(boot, &["grub"]).unwrap()));

        // one volume on the whole disk, inside a VHDX: its folders are the root's
        let blocks: Vec<(u64, Vec<u8>, Option<Vec<bool>>)> = b.chunks(MB).enumerate().map(|(i, c)| (i as u64, c.to_vec(), None)).collect();
        let file = dir.join("ext4.vhdx");
        std::fs::write(&file, build(&Spec { size: b.len() as u64, block: MB as u64, sector: 512, fixed: false, parent: &[], blocks: &blocks, zero: &[] })).unwrap();
        let s = scan(&file, &Progress::default()).unwrap();
        let t = s.tree;
        assert_eq!(s.files, vec![file.clone()]);
        assert_eq!((t.info.source.as_str(), t.info.fs.as_str(), t.info.linux, t.info.label.as_str()), ("VHDX, dynamic", "ext4", true, "ext4.vhdx"));
        assert_eq!(names(&t, t.root), ["Filesystem metadata & reserved", "Free space", "etc", "home", "linked", "lost+found"]);
        assert_eq!(t.name(t.root), "ext4.vhdx");
        assert_eq!(t.used() + t.info.free_bytes, 16 * MB as u64);
        assert_eq!(t.node(t.resolve_from(t.root, &["home", "sam", ".profile"]).unwrap()).size, 807);

        // nothing that is read: the error says what is there
        let mut d = gpt_disk(s_empty(), 512, &[(efi, 2048, 4095, "EFI")]);
        d[MB + 3..MB + 11].copy_from_slice(b"-FVE-FS-");
        let e = scan_disk(&raw(d), "x", "x", "raw", &Progress::default()).err().unwrap();
        assert!(matches!(&e, Error::Unsupported(m) if m.contains("partition 1 is BitLocker-encrypted")), "{e}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn s_empty() -> u64 {
        (4 * MB / 512) as u64
    }

    /// Scans the image whose bytes are `bytes`, as the file `name` would be.
    fn scan_bytes(name: &str, bytes: Vec<u8>) -> Result<Tree, Error> {
        let prog = Progress::default();
        if name.ends_with(".raw") {
            return scan_disk(&raw(bytes), name, name, "raw", &prog);
        }
        let image = vdisk::open_source(Path::new(name), Box::new(bytes), 0)?;
        scan_disk(&*image.disk, name, name, image.format, &prog)
    }

    /// Images with bytes overwritten at random: whatever a damaged image
    /// holds, it is refused or read as far as it goes, and the reader neither
    /// trips nor runs on. (A fixed sequence, so a failure can be found again.)
    #[test]
    fn damaged_images_never_trip_the_readers() {
        let dir = temp_dir("image-damaged");
        let mut images: Vec<(&str, Vec<u8>)> = Vec::new();
        let s = |mb: usize| (mb * MB / 512) as u64;
        let linux = [0xAF, 0x3D, 0xC6, 0x0F, 0x83, 0x84, 0x72, 0x47, 0x8E, 0x79, 0x3D, 0x69, 0xD8, 0x47, 0x7D, 0xE4];
        let mut disk = gpt_disk(s(12), 512, &[(linux, s(1), s(9) - 1, "a"), (linux, s(9), s(11) - 1, "b")]);
        if let Some(ext) = ext_volume(&dir, "vol", 8, &[("a/b/c.txt", 5000), ("big.bin", 200_000), ("d/e", 1)]) {
            disk[MB..9 * MB].copy_from_slice(&ext);
            images.push(("ext.raw", ext));
        }
        // an NTFS volume as mkntfs leaves it, where there is one
        let ntfs = dir.join("ntfs.img");
        std::fs::write(&ntfs, vec![0u8; 8 * MB]).unwrap();
        if Command::new("mkntfs").args(["-F", "-Q", "-q"]).arg(&ntfs).output().is_ok_and(|o| o.status.success()) {
            images.push(("ntfs.raw", std::fs::read(&ntfs).unwrap()));
        }
        let blocks: Vec<(u64, Vec<u8>, Option<Vec<bool>>)> = disk.chunks(MB).enumerate().map(|(i, c)| (i as u64, c.to_vec(), None)).collect();
        images.push(("disk.vhdx", build(&Spec { size: disk.len() as u64, block: MB as u64, sector: 512, fixed: false, parent: &[], blocks: &blocks, zero: &[] })));
        let grains: Vec<(u64, Option<Vec<u8>>)> = disk.chunks(64 << 10).enumerate().filter(|(_, c)| c.iter().any(|&b| b != 0)).map(|(i, c)| (i as u64, Some(c.to_vec()))).collect();
        for (name, stream) in [("disk.vmdk", false), ("stream.vmdk", true)] {
            images.push((name, crate::vdisk::vmdk::tests::sparse(s(12), "", &grains, stream)));
        }
        images.push(("disk.raw", disk));

        // STRATA_DAMAGE_ROUNDS and STRATA_DAMAGE_SEED: more rounds, another sequence
        let env = |k: &str| std::env::var(k).ok().and_then(|v| v.parse::<u64>().ok());
        let rounds = env("STRATA_DAMAGE_ROUNDS").unwrap_or(120);
        let mut state = env("STRATA_DAMAGE_SEED").filter(|&s| s != 0).unwrap_or(0x9E37_79B9_7F4A_7C15);
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for (name, good) in &images {
            assert!(scan_bytes(name, good.clone()).is_ok() || !name.contains("ext") && !name.contains("ntfs"), "{name} as made");
            for round in 0..rounds {
                let mut bad = good.clone();
                // a few bytes or a run of them, mostly where the tables are: the start of the file and of each volume
                for _ in 0..1 + next() % 6 {
                    let near = [0, MB as u64, 2 * MB as u64, 3 * MB as u64, 9 * MB as u64][next() as usize % 5];
                    let at = if next() % 4 == 0 { next() % bad.len() as u64 } else { (near + next() % (300 << 10)) % bad.len() as u64 } as usize;
                    let len = (1 + next() as usize % if next() % 8 == 0 { 3000 } else { 9 }).min(bad.len() - at);
                    let fill = [0x00, 0xFF, next() as u8][next() as usize % 3];
                    for b in &mut bad[at..at + len] {
                        *b = if fill == 0 || fill == 0xFF { fill } else { next() as u8 };
                    }
                }
                let name = *name;
                let done = std::panic::catch_unwind(move || scan_bytes(name, bad).is_ok());
                assert!(done.is_ok(), "{name}, round {round}: the reader tripped");
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
