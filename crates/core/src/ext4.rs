//! ext2, ext3 and ext4 volumes read from their blocks, for Linux disks inside
//! images: the superblock, the group descriptors, inodes and directory blocks.
//! Nothing is mounted and the journal is not replayed, so a volume that was in
//! use when the image was taken is read as its blocks stand.
//!
//! A directory is a file of entries (inode number, name); the inode has the
//! kind, size and block count of what the entry names. Directory blocks are
//! found through the inode's extent tree (ext4) or block map (ext2, ext3), or
//! sit inside the inode itself (inline data). Hashed directories keep their
//! index in blocks that read as empty entries, so every directory is read as a
//! plain list.

use crate::tree::{flags, unix_to_minutes, TreeBuilder};
use crate::vdisk::{le16, le32, Slice};
use crate::walk::{self, Backend, Entry, Progress};
use parking_lot::Mutex;
use rustc_hash::FxHashSet;
use std::cell::RefCell;
use std::io;

const ROOT_INODE: u32 = 2;
const MAGIC: u16 = 0xEF53;

const COMPAT_SPARSE_SUPER2: u32 = 0x200;
const INCOMPAT_FILETYPE: u32 = 0x2;
const INCOMPAT_META_BG: u32 = 0x10;
const INCOMPAT_64BIT: u32 = 0x80;
const RO_SPARSE_SUPER: u32 = 0x1;
const RO_HUGE_FILE: u32 = 0x8;
const RO_BIGALLOC: u32 = 0x200;

// inode flags
const FL_HUGE_FILE: u32 = 0x4_0000;
const FL_EXTENTS: u32 = 0x8_0000;
const FL_INLINE_DATA: u32 = 0x1000_0000;

const S_IFMT: u16 = 0xF000;
const S_IFDIR: u16 = 0x4000;
const S_IFREG: u16 = 0x8000;
const S_IFLNK: u16 = 0xA000;

const EXTENT_MAGIC: u16 = 0xF30A;
/// No directory is larger than this; one that says so is damaged, and is read this far.
const MAX_DIR_BYTES: u64 = 2 << 30;
/// Blocks of an extent tree read for one file before it counts as damaged.
const MAX_TREE_BLOCKS: u32 = 1 << 16;
/// Inode tables are read this much at a time: entries of one directory mostly have inodes side by side.
const TABLE_CHUNK: u64 = 64 << 10;

fn bad(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what.to_string())
}

/// What an inode says, as far as a scan needs it.
struct Inode {
    mode: u16,
    size: u64,
    mtime: i64,
    links: u16,
    /// Bytes allocated to it.
    alloc: u64,
    flags: u32,
    /// Its 60 bytes of block pointers: an extent tree, a block map, or inline data.
    block: [u8; 60],
    /// Inline data that did not fit in `block`.
    more: Vec<u8>,
}

pub struct Ext<'a> {
    vol: &'a Slice<'a>,
    /// Tells this volume's inode tables from another's in a thread's cache.
    id: usize,
    block: u64,
    inode_size: usize,
    inodes_per_group: u32,
    inodes: u32,
    /// The block each group's inode table starts at.
    tables: Vec<u64>,
    filetype: bool,
    huge_file: bool,
    pub total_bytes: u64,
    pub free_bytes: u64,
    pub label: String,
    /// Directories listed so far: one that turns up twice (a damaged volume) is not walked again.
    seen: Mutex<FxHashSet<u32>>,
}

thread_local! {
    /// The piece of an inode table this thread read last: (volume, offset, bytes).
    static TABLE: RefCell<(usize, u64, Vec<u8>)> = const { RefCell::new((0, 0, Vec::new())) };
}

impl<'a> Ext<'a> {
    pub fn open(vol: &'a Slice<'a>) -> io::Result<Ext<'a>> {
        let mut sb = [0u8; 1024];
        vol.read(1024, &mut sb)?;
        if le16(&sb, 0x38) != MAGIC {
            return Err(bad("not an ext volume"));
        }
        let (compat, incompat, ro) = (le32(&sb, 0x5C), le32(&sb, 0x60), le32(&sb, 0x64));
        let wide = incompat & INCOMPAT_64BIT != 0;
        let log_block = le32(&sb, 0x18);
        if log_block > 6 {
            return Err(bad("ext volume with an impossible block size"));
        }
        let block = 1024u64 << log_block;
        let blocks = le32(&sb, 0x04) as u64 | if wide { (le32(&sb, 0x150) as u64) << 32 } else { 0 };
        let first_block = le32(&sb, 0x14) as u64;
        let (blocks_per_group, inodes_per_group) = (le32(&sb, 0x20) as u64, le32(&sb, 0x28));
        let inode_size = if le32(&sb, 0x4C) >= 1 { le16(&sb, 0x58) as usize } else { 128 };
        let desc_size = if wide { (le16(&sb, 0xFE) as usize).max(32) } else { 32 };
        if blocks_per_group == 0 || inodes_per_group == 0 || !(128..=block as usize).contains(&inode_size) || blocks <= first_block || !(32..=1024).contains(&desc_size) {
            return Err(bad("ext volume with a damaged superblock"));
        }
        // no more groups than start inside the volume, whatever the superblock says
        let fit = (vol.len / block).div_ceil(blocks_per_group).max(1);
        let groups = (blocks - first_block).div_ceil(blocks_per_group).min(fit);
        if groups > (1 << 24) {
            return Err(bad("ext volume with a damaged superblock"));
        }
        // free clusters are counted per group; the superblock's own count is only brought up to date now and then
        let cluster = if ro & RO_BIGALLOC != 0 { 1024u64 << le32(&sb, 0x1C).min(30) } else { block };
        let per_block = block / desc_size as u64;
        let first_meta_bg = le32(&sb, 0x104) as u64;
        let backups = [le32(&sb, 0x24C) as u64, le32(&sb, 0x250) as u64];
        // groups that start with a copy of the superblock: all of them, or 0, 1 and powers of 3, 5 and 7
        let has_super = |g: u64| {
            let power_of = |n: u64| {
                let mut p = n;
                while p < g {
                    p *= n;
                }
                p == g
            };
            if compat & COMPAT_SPARSE_SUPER2 != 0 {
                g == 0 || backups.contains(&g)
            } else {
                ro & RO_SPARSE_SUPER == 0 || g <= 1 || power_of(3) || power_of(5) || power_of(7)
            }
        };
        let mut tables = Vec::with_capacity(groups as usize);
        let mut free = 0u64;
        let mut buf = vec![0u8; block as usize];
        for n in 0..groups.div_ceil(per_block) {
            // the descriptors follow the superblock, or (meta_bg) each block of them starts the groups it describes
            let at = if incompat & INCOMPAT_META_BG == 0 || n < first_meta_bg {
                first_block + 1 + n
            } else {
                let g = n * per_block;
                first_block + g * blocks_per_group + has_super(g) as u64
            };
            vol.read(at.saturating_mul(block), &mut buf)?;
            for d in buf.chunks_exact(desc_size).take((groups - n * per_block).min(per_block) as usize) {
                let big = desc_size >= 64;
                tables.push(le32(d, 0x08) as u64 | if big { (le32(d, 0x28) as u64) << 32 } else { 0 });
                free += le16(d, 0x0C) as u64 | if big { (le16(d, 0x2C) as u64) << 16 } else { 0 };
            }
        }
        let name = &sb[0x78..0x88];
        let label = String::from_utf8_lossy(&name[..name.iter().position(|&b| b == 0).unwrap_or(16)]).into_owned();
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(1);
        Ok(Ext {
            vol,
            id: NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            block,
            inode_size,
            inodes_per_group,
            inodes: le32(&sb, 0x00),
            tables,
            filetype: incompat & INCOMPAT_FILETYPE != 0,
            huge_file: ro & RO_HUGE_FILE != 0,
            total_bytes: blocks.saturating_mul(block),
            free_bytes: free.saturating_mul(cluster).min(blocks.saturating_mul(block)),
            label,
            seen: Mutex::new(FxHashSet::default()),
        })
    }

    fn inode(&self, ino: u32) -> io::Result<Inode> {
        if ino == 0 || ino > self.inodes {
            return Err(bad("inode number out of range"));
        }
        let (group, index) = ((ino - 1) / self.inodes_per_group, (ino - 1) % self.inodes_per_group);
        let table = self.tables.get(group as usize).copied().filter(|&t| t != 0).ok_or_else(|| bad("inode in a group without a table"))?;
        let at = table.saturating_mul(self.block).saturating_add(index as u64 * self.inode_size as u64);
        let chunk = at / TABLE_CHUNK * TABLE_CHUNK;
        let me = self.id;
        TABLE.with(|t| {
            let mut t = t.borrow_mut();
            if t.0 != me || t.1 != chunk || t.2.is_empty() {
                // an inode may straddle the end of the chunk
                t.2.resize(TABLE_CHUNK as usize + self.inode_size, 0);
                t.0 = 0;
                self.vol.read(chunk, &mut t.2)?;
                (t.0, t.1) = (me, chunk);
            }
            let i = &t.2[(at - chunk) as usize..(at - chunk) as usize + self.inode_size];
            let flags = le32(i, 0x20);
            let units = le32(i, 0x1C) as u64 | (le16(i, 0x74) as u64) << 32;
            // counted in 512-byte units, or in blocks for the huge files of a volume that has them
            let alloc = if self.huge_file && flags & FL_HUGE_FILE != 0 { units.saturating_mul(self.block) } else { units * 512 };
            let extra = if self.inode_size > 128 { le16(i, 0x80) as usize } else { 0 };
            // seconds since 1970 in 34 bits: the two high ones are in the "extra" field
            let mut mtime = le32(i, 0x10) as i32 as i64;
            if 128 + extra >= 0x8C && self.inode_size >= 0x8C {
                mtime += ((le32(i, 0x88) & 3) as i64) << 32;
            }
            let mut more = Vec::new();
            if flags & FL_INLINE_DATA != 0 {
                more = inline_tail(i, 128 + extra).unwrap_or_default();
            }
            Ok(Inode {
                mode: le16(i, 0x00),
                size: le32(i, 0x04) as u64 | (le32(i, 0x6C) as u64) << 32,
                mtime,
                links: le16(i, 0x1A),
                alloc,
                flags,
                block: i[0x28..0x64].try_into().unwrap(),
                more,
            })
        })
    }

    /// The runs of blocks (first block, count) that hold the first `want` blocks of a file.
    fn runs(&self, ino: &Inode, want: u64) -> io::Result<Vec<(u64, u64)>> {
        let mut out = Vec::new();
        if ino.flags & FL_EXTENTS != 0 {
            let mut budget = MAX_TREE_BLOCKS;
            self.extents(&ino.block, None, want, &mut out, &mut budget)?;
        } else {
            // twelve blocks, then a block of block numbers, one of such blocks, one of those
            let mut left = want;
            for i in 0..12 {
                self.mapped(le32(&ino.block, 4 * i) as u64, 0, &mut left, &mut out)?;
            }
            for level in 1..=3 {
                self.mapped(le32(&ino.block, 4 * (11 + level)) as u64, level, &mut left, &mut out)?;
            }
        }
        Ok(out)
    }

    fn extents(&self, node: &[u8], depth: Option<u16>, want: u64, out: &mut Vec<(u64, u64)>, budget: &mut u32) -> io::Result<()> {
        let (entries, here) = (le16(node, 2) as usize, le16(node, 6));
        if le16(node, 0) != EXTENT_MAGIC || here > 5 || depth.is_some_and(|d| d != here) || 12 + 12 * entries > node.len() {
            return Err(bad("damaged extent tree"));
        }
        for e in node[12..12 + 12 * entries].as_chunks::<12>().0 {
            let first = le32(e, 0) as u64;
            if first >= want || out.len() > (1 << 20) {
                break;
            }
            if here == 0 {
                // more than 32768 blocks: an extent set aside but never written
                let len = le16(e, 4) as u64;
                if len <= 32768 {
                    out.push((le32(e, 8) as u64 | (le16(e, 6) as u64) << 32, len.min(want - first)));
                }
            } else {
                *budget = budget.checked_sub(1).ok_or_else(|| bad("damaged extent tree"))?;
                let mut child = vec![0u8; self.block as usize];
                self.vol.read((le32(e, 4) as u64 | (le16(e, 8) as u64) << 32).saturating_mul(self.block), &mut child)?;
                self.extents(&child, Some(here - 1), want, out, budget)?;
            }
        }
        Ok(())
    }

    /// Block `at` of a block map: a data block (level 0) or a block of block numbers.
    fn mapped(&self, at: u64, level: usize, left: &mut u64, out: &mut Vec<(u64, u64)>) -> io::Result<()> {
        let covers = (self.block / 4).pow(level as u32);
        if *left == 0 {
            return Ok(());
        }
        if at == 0 {
            // a hole
            *left = left.saturating_sub(covers);
            return Ok(());
        }
        if level == 0 {
            match out.last_mut() {
                Some(r) if r.0 + r.1 == at => r.1 += 1,
                _ => out.push((at, 1)),
            }
            *left -= 1;
            return Ok(());
        }
        let mut table = vec![0u8; self.block as usize];
        self.vol.read(at.saturating_mul(self.block), &mut table)?;
        for e in table.as_chunks::<4>().0 {
            self.mapped(u32::from_le_bytes(*e) as u64, level - 1, left, out)?;
        }
        Ok(())
    }

    /// Adds the entries of one directory block.
    fn entries(&self, dir: u32, b: &[u8], entries: &mut Vec<Entry>, names: &mut Vec<u8>) {
        let mut off = 0;
        while off + 8 <= b.len() {
            let ino = le32(b, off);
            let raw = le16(b, off + 4) as usize;
            // a 64 KiB block cannot say its own length in 16 bits
            let len = if b.len() >= 65536 && (raw == 0 || raw == 65535) { 65536 } else { raw };
            if len < 8 || off + len > b.len() {
                break;
            }
            let name_len = if self.filetype { b[off + 6] as usize } else { le16(b, off + 6) as usize };
            let name = b.get(off + 8..off + 8 + name_len).filter(|_| 8 + name_len <= len);
            off += len;
            let Some(name) = name.filter(|n| ino != 0 && ino != dir && !n.is_empty() && *n != b"." && *n != b"..") else { continue };
            // an entry whose inode is gone or was never written is left over, not a file
            let Ok(i) = self.inode(ino) else { continue };
            if i.mode == 0 {
                continue;
            }
            // (no file takes more than the volume has: a larger figure is a damaged inode's)
            let mut e = Entry { mtime: unix_to_minutes(i.mtime), alloc: i.alloc.min(self.total_bytes), id: ino as u64, ..Default::default() };
            match i.mode & S_IFMT {
                S_IFDIR => {
                    e.flags |= flags::DIR;
                    e.descend = self.seen.lock().insert(ino);
                }
                kind => {
                    e.size = i.size;
                    if kind == S_IFLNK {
                        e.flags |= flags::SYMLINK;
                    }
                    if kind == S_IFREG && i.links > 1 {
                        e.key = ino as u64 | 1 << 63;
                    }
                }
            }
            if name[0] == b'.' {
                e.flags |= flags::HIDDEN;
            }
            e.name_off = names.len() as u32;
            match std::str::from_utf8(name) {
                Ok(s) => names.extend_from_slice(s.as_bytes()),
                Err(_) => names.extend_from_slice(String::from_utf8_lossy(name).as_bytes()),
            }
            e.name_len = (names.len() - e.name_off as usize).min(u16::MAX as usize) as u16;
            entries.push(e);
        }
    }

    fn list(&self, dir: u32, entries: &mut Vec<Entry>, names: &mut Vec<u8>) -> io::Result<()> {
        let i = self.inode(dir)?;
        if i.mode & S_IFMT != S_IFDIR {
            return Err(bad("not a directory"));
        }
        if i.flags & FL_INLINE_DATA != 0 {
            // the parent's inode number, then entries; more of them in an attribute
            self.entries(dir, &i.block[4..], entries, names);
            self.entries(dir, &i.more, entries, names);
            return Ok(());
        }
        let block = self.block as usize;
        let mut buf = Vec::new();
        for (first, count) in self.runs(&i, i.size.min(MAX_DIR_BYTES).div_ceil(self.block))? {
            let mut done = 0;
            while done < count {
                let n = (count - done).min(256);
                buf.resize(n as usize * block, 0);
                self.vol.read(first.saturating_add(done).saturating_mul(self.block), &mut buf)?;
                for b in buf.chunks_exact(block) {
                    self.entries(dir, b, entries, names);
                }
                done += n;
            }
        }
        Ok(())
    }
}

/// The value of the `system.data` attribute kept inside an inode after
/// `start`: the rest of a small directory or file whose data is inline.
fn inline_tail(inode: &[u8], start: usize) -> Option<Vec<u8>> {
    let attrs = inode.get(start..)?;
    if attrs.len() < 8 || le32(attrs, 0) != 0xEA02_0000 {
        return None;
    }
    let first = 4;
    let mut at = first;
    while at + 16 <= attrs.len() {
        let (name_len, index) = (attrs[at] as usize, attrs[at + 1]);
        if name_len == 0 && index == 0 {
            break;
        }
        let name = attrs.get(at + 16..at + 16 + name_len)?;
        // index 7 is the "system." namespace
        if index == 7 && name == b"data" {
            let (off, size) = (le16(attrs, at + 2) as usize, le32(attrs, at + 8) as usize);
            return attrs.get(first + off..first + off + size).map(<[u8]>::to_vec);
        }
        at += (16 + name_len).div_ceil(4) * 4;
    }
    None
}

impl Backend for Ext<'_> {
    /// An inode number.
    type Dir = u32;

    fn read_dir(&self, dir: &u32, entries: &mut Vec<Entry>, names: &mut Vec<u8>) -> io::Result<()> {
        self.list(*dir, entries, names)
    }

    fn child(&self, _: &u32, _: &[u8], e: &Entry) -> u32 {
        e.id as u32
    }
}

pub struct ExtScan {
    pub builder: TreeBuilder,
    pub total_bytes: u64,
    pub free_bytes: u64,
    pub label: String,
}

/// Scans the ext volume `vol`; the root of the result is named `name`.
pub fn scan(vol: &Slice, name: &str, prog: &Progress, threads: usize) -> io::Result<ExtScan> {
    let fs = Ext::open(vol)?;
    // a volume without a readable root has nothing to show
    let root = fs.inode(ROOT_INODE)?;
    if root.mode & S_IFMT != S_IFDIR {
        return Err(bad("ext volume without a root directory"));
    }
    fs.seen.lock().insert(ROOT_INODE);
    let builder = walk::walk(&fs, ROOT_INODE, name, false, prog, threads);
    Ok(ExtScan { builder, total_bytes: fs.total_bytes, free_bytes: fs.free_bytes, label: fs.label.clone() })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::tree::{Tree, TreeInfo};
    use crate::vdisk::vhdx::tests::temp_dir;
    use crate::vdisk::{Disk, Raw};
    use std::os::unix::fs::MetadataExt;
    use std::path::Path;
    use std::process::Command;

    fn have(tool: &str) -> bool {
        Command::new(tool).arg("-V").output().is_ok()
    }

    /// A folder with what a Linux home has: nested folders, a big folder,
    /// empty files, links of both kinds, dot files, names in other scripts.
    fn populate(src: &Path) {
        let w = |p: &str, n: usize| {
            let p = src.join(p);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, (0..n).map(|i| (i * 7 + n) as u8).collect::<Vec<u8>>()).unwrap();
        };
        w("etc/hostname", 6);
        w("home/sam/.bashrc", 3771);
        w("home/sam/.cache/pip/http/big.bin", 300_000);
        w("home/sam/notes/Größe 日本語 файл.txt", 4321);
        w("home/sam/empty", 0);
        w("var/log/syslog", 70_000);
        w(&format!("{}/leaf.txt", (0..20).map(|i| format!("d{i}")).collect::<Vec<_>>().join("/")), 777);
        for i in 0..3000 {
            w(&format!("usr/lib/many/entry_with_a_fairly_long_name_{i:05}.so"), i % 3 * 50);
        }
        std::fs::create_dir_all(src.join("home/sam/emptydir")).unwrap();
        std::fs::hard_link(src.join("var/log/syslog"), src.join("var/log/syslog.1")).unwrap();
        std::fs::hard_link(src.join("var/log/syslog"), src.join("home/sam/linked")).unwrap();
        std::os::unix::fs::symlink("../../etc/hostname", src.join("home/sam/short-link")).unwrap();
        std::os::unix::fs::symlink(format!("/{}", "long/".repeat(30)), src.join("home/sam/long-link")).unwrap();
        // a file that is one large hole (mke2fs cuts a hole at the end short on some volumes)
        let f = std::fs::File::create(src.join("var/sparse.img")).unwrap();
        std::os::unix::fs::FileExt::write_at(&f, b"data", (8 << 20) - 4).unwrap();
    }

    fn all_paths(t: &Tree) -> Vec<(String, u32)> {
        let mut v = Vec::new();
        t.for_each_in(t.root, |id, _| {
            if id != t.root {
                v.push((t.rel_path(t.root, id).replace('\\', "/"), id));
            }
        });
        v.sort();
        v
    }

    fn check(dir: &Path, src: &Path, name: &str, options: &[&str]) {
        let img = dir.join(format!("{name}.img"));
        let made = Command::new("mkfs.ext4").args(["-q", "-F", "-d"]).arg(src).args(options).arg(&img).arg("48M").output().unwrap();
        assert!(made.status.success(), "{name}: mkfs.ext4 {options:?}: {}", String::from_utf8_lossy(&made.stderr));
        let disk = Raw::open(&img).unwrap();
        let vol = Slice { disk: &disk, start: 0, len: disk.size() };
        let prog = Progress::default();
        let s = scan(&vol, "disk", &prog, 4).unwrap();
        let (total, free) = (s.total_bytes, s.free_bytes);
        let t = s.builder.finalize(TreeInfo { linux: true, root_path: "/".into(), ..Default::default() });
        assert_eq!(prog.errors.load(std::sync::atomic::Ordering::Relaxed), 0, "{name}");

        // every file and folder of the source, and nothing else but lost+found
        let ours: Vec<(String, u32)> = all_paths(&t).into_iter().filter(|(p, _)| p != "lost+found").collect();
        let mut theirs = Vec::new();
        let mut stack = vec![src.to_path_buf()];
        while let Some(d) = stack.pop() {
            for e in std::fs::read_dir(&d).unwrap().flatten() {
                let m = e.path().symlink_metadata().unwrap();
                if m.is_dir() {
                    stack.push(e.path());
                }
                theirs.push((e.path().strip_prefix(src).unwrap().to_string_lossy().into_owned(), m));
            }
        }
        theirs.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(ours.iter().map(|o| &o.0).collect::<Vec<_>>(), theirs.iter().map(|o| &o.0).collect::<Vec<_>>(), "{name}");
        for ((path, id), (_, m)) in ours.iter().zip(&theirs) {
            let n = t.node(*id);
            let hidden = path.rsplit('/').next().unwrap().starts_with('.');
            assert_eq!(n.is_dir(), m.is_dir(), "{name}: {path}");
            assert_eq!(n.flags & flags::SYMLINK != 0, m.file_type().is_symlink(), "{name}: {path}");
            assert_eq!(n.flags & flags::HIDDEN != 0, hidden, "{name}: {path}");
            if !m.is_dir() {
                assert_eq!(n.size, m.len(), "{name}: {path}");
                assert_eq!(n.flags & flags::HARDLINK != 0, m.is_file() && m.nlink() > 1, "{name}: {path}");
                assert_eq!(n.mtime, unix_to_minutes(m.mtime()), "{name}: {path}");
            }
        }
        let node = |p: &str| t.node(ours.iter().find(|o| o.0 == p).unwrap_or_else(|| panic!("{name}: {p}")).1);
        // allocation as the volume counts it: whole blocks, holes left out, one copy of a linked file
        let block = options.iter().find_map(|o| ["1024", "16384"].contains(o).then(|| o.parse().unwrap())).unwrap_or(4096);
        // (a block-mapped file also counts the blocks of its map)
        assert!((300_000..300_000 + 8 * block).contains(&node("home/sam/.cache/pip/http/big.bin").alloc), "{name}: {}", node("home/sam/.cache/pip/http/big.bin").alloc);
        assert!(node("var/sparse.img").alloc <= 3 * block, "{name}");
        assert_eq!(node("home/sam/empty").alloc, 0, "{name}");
        let links = [node("var/log/syslog"), node("var/log/syslog.1"), node("home/sam/linked")];
        assert_eq!(links.iter().filter(|n| n.flags & flags::LINK_DUP == 0).count(), 1, "{name}");
        assert_eq!(t.node(t.root).files as usize, theirs.iter().filter(|m| !m.1.is_dir()).count(), "{name}");

        // the volume's own figures, against e2fsprogs
        assert_eq!(total, 48 << 20, "{name}");
        if have("dumpe2fs") {
            let out = Command::new("dumpe2fs").arg("-h").arg(&img).output().unwrap();
            let text = String::from_utf8_lossy(&out.stdout);
            let field = |k: &str| text.lines().find_map(|l| l.strip_prefix(k)).map(|v| v.trim().parse::<u64>().unwrap());
            let unit = field("Cluster size:").or(field("Block size:")).unwrap();
            let want = field("Free blocks:").unwrap() / (unit / field("Block size:").unwrap()).max(1) * unit;
            // dumpe2fs prints free blocks; with clusters a block count rounds down to them
            assert!(free.abs_diff(want) < unit.max(1), "{name}: free {free} != {want}");
        }
        assert!(t.used() + free <= total, "{name}");
    }

    #[test]
    fn volumes_made_by_mkfs_read_like_the_folder_they_were_made_from() {
        if !have("mkfs.ext4") {
            eprintln!("skipped: no mkfs.ext4 here");
            return;
        }
        let dir = temp_dir("ext4");
        let src = dir.join("src");
        populate(&src);
        check(&dir, &src, "ext4", &[]);
        check(&dir, &src, "ext4-1k", &["-b", "1024"]);
        check(&dir, &src, "ext4-narrow", &["-O", "^64bit,^metadata_csum,^flex_bg", "-I", "128"]);
        check(&dir, &src, "ext4-inline", &["-O", "inline_data"]);
        check(&dir, &src, "ext4-bigalloc", &["-O", "bigalloc", "-C", "16384"]);
        check(&dir, &src, "ext4-metabg", &["-O", "meta_bg,^resize_inode", "-g", "4096"]);
        check(&dir, &src, "ext3", &["-t", "ext3"]);
        check(&dir, &src, "ext2-1k", &["-t", "ext2", "-b", "1024"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn what_is_not_an_ext_volume_is_refused() {
        let disk = crate::vdisk::part::tests::raw(vec![0x5A; 1 << 20]);
        let vol = Slice { disk: &disk, start: 0, len: disk.size() };
        assert!(scan(&vol, "x", &Progress::default(), 2).is_err());
        // a superblock with the signature and nothing sane behind it
        let mut d = vec![0u8; 1 << 20];
        d[1024 + 0x38..1024 + 0x3A].copy_from_slice(&MAGIC.to_le_bytes());
        let disk = crate::vdisk::part::tests::raw(d);
        let vol = Slice { disk: &disk, start: 0, len: disk.size() };
        assert!(scan(&vol, "x", &Progress::default(), 2).is_err());
    }
}
