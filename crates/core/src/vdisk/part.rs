//! What is on a disk: its partitions (MBR, GPT) and the file system each
//! volume starts with.

use super::{crc32, le16, le32, le64, Disk, Slice};
use std::io;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scheme {
    /// No partition table: the disk is one volume (a WSL disk, a USB stick).
    None,
    Mbr,
    Gpt,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Part {
    /// Its number as the table counts it, from 1.
    pub number: u32,
    pub start: u64,
    pub len: u64,
    /// What the table says it is for ("EFI system partition"); empty when it says nothing known.
    pub purpose: &'static str,
    /// The name a GPT gives it.
    pub name: String,
}

const fn guid(d1: u32, d2: u16, d3: u16, d4: [u8; 8]) -> [u8; 16] {
    let (a, b, c) = (d1.to_le_bytes(), d2.to_le_bytes(), d3.to_le_bytes());
    [a[0], a[1], a[2], a[3], b[0], b[1], c[0], c[1], d4[0], d4[1], d4[2], d4[3], d4[4], d4[5], d4[6], d4[7]]
}

/// Part of a Windows dynamic disk or a storage pool: the volumes span disks.
pub const DYNAMIC: &str = "Windows dynamic disk";
pub const POOL: &str = "Storage Spaces pool";

const GPT_TYPES: &[([u8; 16], &str)] = &[
    (guid(0xC12A7328, 0xF81F, 0x11D2, [0xBA, 0x4B, 0x00, 0xA0, 0xC9, 0x3E, 0xC9, 0x3B]), "EFI system partition"),
    (guid(0xE3C9E316, 0x0B5C, 0x4DB8, [0x81, 0x7D, 0xF9, 0x2D, 0xF0, 0x02, 0x15, 0xAE]), "Microsoft reserved partition"),
    (guid(0xEBD0A0A2, 0xB9E5, 0x4433, [0x87, 0xC0, 0x68, 0xB6, 0xB7, 0x26, 0x99, 0xC7]), "Basic data partition"),
    (guid(0xDE94BBA4, 0x06D1, 0x4D40, [0xA1, 0x6A, 0xBF, 0xD5, 0x01, 0x79, 0xD6, 0xAC]), "Windows recovery partition"),
    (guid(0x5808C8AA, 0x7E8F, 0x42E0, [0x85, 0xD2, 0xE1, 0xE9, 0x04, 0x34, 0xCF, 0xB3]), DYNAMIC),
    (guid(0xAF9B60A0, 0x1431, 0x4F62, [0xBC, 0x68, 0x33, 0x11, 0x71, 0x4A, 0x69, 0xAD]), DYNAMIC),
    (guid(0xE75CAF8F, 0xF680, 0x4CEE, [0xAF, 0xA3, 0xB0, 0x01, 0xE5, 0x6E, 0xFC, 0x2D]), POOL),
    (guid(0x0FC63DAF, 0x8483, 0x4772, [0x8E, 0x79, 0x3D, 0x69, 0xD8, 0x47, 0x7D, 0xE4]), "Linux partition"),
    (guid(0x4F68BCE3, 0xE8CD, 0x4DB1, [0x96, 0xE7, 0xFB, 0xCA, 0xF9, 0x84, 0xB7, 0x09]), "Linux root partition"),
    (guid(0x933AC7E1, 0x2EB4, 0x4F13, [0xB8, 0x44, 0x0E, 0x14, 0xE2, 0xAE, 0xF9, 0x15]), "Linux home partition"),
    (guid(0xBC13C2FF, 0x59E6, 0x4262, [0xA3, 0x52, 0xB2, 0x75, 0xFD, 0x6F, 0x71, 0x72]), "Linux boot partition"),
    (guid(0x0657FD6D, 0xA4AB, 0x43C4, [0x84, 0xE5, 0x09, 0x33, 0xC8, 0x4B, 0x4F, 0x4F]), "Linux swap"),
    (guid(0xE6D6D379, 0xF507, 0x44C2, [0xA2, 0x3C, 0x23, 0x8F, 0x2A, 0x3D, 0xF9, 0x28]), "Linux LVM"),
    (guid(0xA19D880F, 0x05FC, 0x4D3B, [0xA0, 0x06, 0x74, 0x3F, 0x0F, 0x84, 0x91, 0x1E]), "Linux RAID"),
    (guid(0x21686148, 0x6449, 0x6E6F, [0x74, 0x4E, 0x65, 0x65, 0x64, 0x45, 0x46, 0x49]), "BIOS boot partition"),
    (guid(0x7C3457EF, 0x0000, 0x11AA, [0xAA, 0x11, 0x00, 0x30, 0x65, 0x43, 0xEC, 0xAC]), "Apple APFS"),
    (guid(0x48465300, 0x0000, 0x11AA, [0xAA, 0x11, 0x00, 0x30, 0x65, 0x43, 0xEC, 0xAC]), "Apple HFS+"),
];

fn mbr_purpose(ty: u8) -> &'static str {
    match ty {
        0x01 | 0x04 | 0x06 | 0x0B | 0x0C | 0x0E => "FAT partition",
        0x07 => "Windows partition",
        0x27 => "Windows recovery partition",
        0x42 => DYNAMIC,
        0x82 => "Linux swap",
        0x83 => "Linux partition",
        0x8E => "Linux LVM",
        0xFD => "Linux RAID",
        0xEF => "EFI system partition",
        0xA5 | 0xA6 | 0xA9 => "BSD partition",
        0xAF => "Apple HFS+",
        _ => "",
    }
}

/// The partitions of `disk`, in the order of their place on it. A disk
/// without a partition table has none: it is one volume.
pub fn partitions(disk: &dyn Disk) -> io::Result<(Scheme, Vec<Part>)> {
    let own = disk.sector().max(512) as u64;
    // a GPT counts in sectors of the disk it was written for
    for sector in [own, if own == 512 { 4096 } else { 512 }] {
        if let Some(parts) = gpt(disk, sector)? {
            return Ok((Scheme::Gpt, parts));
        }
    }
    Ok(match mbr(disk, own)? {
        Some(parts) => (Scheme::Mbr, parts),
        None => (Scheme::None, Vec::new()),
    })
}

struct GptHeader {
    entries_lba: u64,
    count: u32,
    entry_size: u32,
    checked: bool,
}

fn gpt_header(disk: &dyn Disk, lba: u64, sector: u64) -> io::Result<Option<GptHeader>> {
    let mut h = vec![0u8; sector as usize];
    disk.read_at(lba.saturating_mul(sector), &mut h)?;
    let size = le32(&h, 12) as usize;
    if &h[..8] != b"EFI PART" || !(92..=h.len()).contains(&size) {
        return Ok(None);
    }
    let checked = crc32(&[&h[..16], &[0; 4], &h[20..size]]) == le32(&h, 16);
    let (count, entry_size) = (le32(&h, 80), le32(&h, 84));
    if !(128..=4096).contains(&entry_size) || count > 4096 {
        return Ok(None);
    }
    Ok(Some(GptHeader { entries_lba: le64(&h, 72), count, entry_size, checked }))
}

fn gpt(disk: &dyn Disk, sector: u64) -> io::Result<Option<Vec<Part>>> {
    let last = (disk.size() / sector).saturating_sub(1);
    let (first, backup) = (gpt_header(disk, 1, sector)?, if last > 1 { gpt_header(disk, last, sector)? } else { None });
    // the copy at the end of the disk when the one at its start is damaged
    let h = match (first, backup) {
        (Some(a), _) if a.checked => a,
        (_, Some(b)) if b.checked => b,
        (Some(a), _) => a,
        (None, Some(b)) => b,
        (None, None) => return Ok(None),
    };
    let mut raw = vec![0u8; h.count as usize * h.entry_size as usize];
    disk.read_at(h.entries_lba.saturating_mul(sector), &mut raw)?;
    let mut parts = Vec::new();
    for (i, e) in raw.chunks_exact(h.entry_size as usize).enumerate() {
        let (first, last) = (le64(e, 32), le64(e, 40));
        if e[..16] == [0; 16] || last < first || first.saturating_mul(sector) >= disk.size() {
            continue;
        }
        let name: Vec<u16> = e[56..128].as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).take_while(|&c| c != 0).collect();
        let purpose = GPT_TYPES.iter().find(|t| t.0 == e[..16]).map_or("", |t| t.1);
        let start = first * sector;
        let len = (last - first).saturating_add(1).saturating_mul(sector).min(disk.size() - start);
        parts.push(Part { number: i as u32 + 1, start, len, purpose, name: String::from_utf16_lossy(&name) });
    }
    parts.sort_by_key(|p| p.start);
    Ok(Some(parts))
}

/// The four entries of a boot record: (type, first sector, sectors).
fn mbr_entries(b: &[u8]) -> Option<[(u8, u64, u64); 4]> {
    if b[510] != 0x55 || b[511] != 0xAA {
        return None;
    }
    let mut out = [(0, 0, 0); 4];
    for (i, o) in out.iter_mut().enumerate() {
        let e = &b[446 + 16 * i..462 + 16 * i];
        // the first byte marks the partition to boot from, or is zero
        if e[0] & 0x7F != 0 {
            return None;
        }
        *o = (e[4], le32(e, 8) as u64, le32(e, 12) as u64);
    }
    Some(out)
}

fn mbr(disk: &dyn Disk, sector: u64) -> io::Result<Option<Vec<Part>>> {
    let mut b = [0u8; 512];
    disk.read_at(0, &mut b)?;
    let sectors = disk.size() / sector;
    // the boot sector of a file system ends in the same signature as a partition table
    let whole = Slice { disk, start: 0, len: disk.size() };
    if matches!(detect(&whole)?, Fs::Ntfs | Fs::BitLocker | Fs::Fat | Fs::ExFat | Fs::Refs) {
        return Ok(None);
    }
    let Some(entries) = mbr_entries(&b) else { return Ok(None) };
    let used = |e: &(u8, u64, u64)| e.0 != 0 && e.2 != 0;
    if !entries.iter().any(used) || entries.iter().filter(|e| used(e)).any(|e| e.1 == 0 || e.1 >= sectors) {
        return Ok(None);
    }
    let mut parts = Vec::new();
    let mut add = |number: u32, ty: u8, first: u64, count: u64| {
        let start = first * sector;
        if start < disk.size() && count > 0 {
            parts.push(Part { number, start, len: (count * sector).min(disk.size() - start), purpose: mbr_purpose(ty), name: String::new() });
        }
    };
    let extended = |ty: u8| matches!(ty, 0x05 | 0x0F | 0x85);
    let mut logical = 5;
    for (i, e) in entries.iter().enumerate().filter(|(_, e)| used(e)) {
        if !extended(e.0) {
            // the placeholder that keeps old tools off a GPT disk whose table is gone
            if e.0 != 0xEE {
                add(i as u32 + 1, e.0, e.1, e.2);
            }
            continue;
        }
        // logical partitions: a chain of boot records, each with one partition and the place of the next record
        let (base, mut at) = (e.1, e.1);
        for _ in 0..128 {
            disk.read_at(at * sector, &mut b)?;
            let Some(inner) = mbr_entries(&b) else { break };
            if used(&inner[0]) && !extended(inner[0].0) {
                add(logical, inner[0].0, at + inner[0].1, inner[0].2);
                logical += 1;
            }
            if !used(&inner[1]) || !extended(inner[1].0) || base + inner[1].1 <= at {
                break;
            }
            at = base + inner[1].1;
        }
    }
    parts.sort_by_key(|p| p.start);
    Ok(Some(parts))
}

/// What a volume starts with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fs {
    Ntfs,
    /// ext2, ext3 or ext4.
    Ext,
    BitLocker,
    Fat,
    ExFat,
    Refs,
    Xfs,
    Btrfs,
    Lvm,
    Swap,
    Luks,
    Apfs,
    Hfs,
    /// Nothing but zeros where a file system starts.
    Empty,
    Unknown,
}

impl Fs {
    pub fn name(self) -> &'static str {
        match self {
            Fs::Ntfs => "NTFS",
            Fs::Ext => "ext4",
            Fs::BitLocker => "BitLocker-encrypted",
            Fs::Fat => "FAT",
            Fs::ExFat => "exFAT",
            Fs::Refs => "ReFS",
            Fs::Xfs => "XFS",
            Fs::Btrfs => "Btrfs",
            Fs::Lvm => "LVM",
            Fs::Swap => "swap",
            Fs::Luks => "LUKS-encrypted",
            Fs::Apfs => "APFS",
            Fs::Hfs => "HFS+",
            Fs::Empty => "empty",
            Fs::Unknown => "unknown",
        }
    }
}

/// The file system `vol` holds, by the signatures at its start.
pub fn detect(vol: &Slice) -> io::Result<Fs> {
    // the last signature looked for is Btrfs's, at 64 KiB + 64
    let mut b = vec![0u8; 0x10100];
    vol.read(0, &mut b)?;
    let at = |o: usize, s: &[u8]| &b[o..o + s.len()] == s;
    Ok(if at(3, b"NTFS    ") {
        Fs::Ntfs
    } else if at(3, b"-FVE-FS-") {
        Fs::BitLocker
    } else if at(3, b"EXFAT   ") {
        Fs::ExFat
    } else if at(3, b"ReFS\0") {
        Fs::Refs
    } else if at(510, &[0x55, 0xAA]) && (at(0x36, b"FAT1") || at(0x52, b"FAT32")) {
        Fs::Fat
    } else if at(0, b"XFSB") {
        Fs::Xfs
    } else if at(0, b"LUKS\xba\xbe") {
        Fs::Luks
    } else if (0..4).any(|s| at(s * 512, b"LABELONE") && at(s * 512 + 24, b"LVM2")) {
        Fs::Lvm
    } else if le16(&b, 1024 + 0x38) == 0xEF53 {
        Fs::Ext
    } else if at(0x10040, b"_BHRfS_M") {
        Fs::Btrfs
    } else if at(4086, b"SWAPSPACE2") || at(4086, b"SWAP-SPACE") || at(65526, b"SWAPSPACE2") {
        Fs::Swap
    } else if at(32, b"NXSB") {
        Fs::Apfs
    } else if at(1024, b"H+") || at(1024, b"HX") {
        Fs::Hfs
    } else if b.iter().all(|&x| x == 0) {
        Fs::Empty
    } else {
        Fs::Unknown
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::vdisk::Raw;

    pub fn raw(bytes: Vec<u8>) -> Raw {
        let size = bytes.len() as u64;
        Raw { src: Box::new(bytes), start: 0, size }
    }

    fn put_mbr_entry(b: &mut [u8], slot: usize, ty: u8, first: u32, count: u32) {
        let e = &mut b[446 + 16 * slot..462 + 16 * slot];
        e[4] = ty;
        e[8..12].copy_from_slice(&first.to_le_bytes());
        e[12..16].copy_from_slice(&count.to_le_bytes());
        b[510] = 0x55;
        b[511] = 0xAA;
    }

    /// A GPT disk image of `sectors` sectors with `parts` (type, first, last sector, name).
    pub fn gpt_disk(sectors: u64, sector: usize, parts: &[([u8; 16], u64, u64, &str)]) -> Vec<u8> {
        let mut d = vec![0u8; sectors as usize * sector];
        put_mbr_entry(&mut d, 0, 0xEE, 1, u32::MAX);
        let mut entries = vec![0u8; 128 * 128];
        for (i, (ty, first, last, name)) in parts.iter().enumerate() {
            let e = &mut entries[128 * i..128 * (i + 1)];
            e[..16].copy_from_slice(ty);
            e[16..32].fill(i as u8 + 1);
            e[32..40].copy_from_slice(&first.to_le_bytes());
            e[40..48].copy_from_slice(&last.to_le_bytes());
            for (k, c) in name.encode_utf16().enumerate() {
                e[56 + 2 * k..58 + 2 * k].copy_from_slice(&c.to_le_bytes());
            }
        }
        let table_sectors = entries.len().div_ceil(sector) as u64;
        for (lba, entries_lba) in [(1, 2), (sectors - 1, sectors - 1 - table_sectors)] {
            let mut h = vec![0u8; 92];
            h[..8].copy_from_slice(b"EFI PART");
            h[8..12].copy_from_slice(&0x0001_0000u32.to_le_bytes());
            h[12..16].copy_from_slice(&92u32.to_le_bytes());
            h[24..32].copy_from_slice(&lba.to_le_bytes());
            h[72..80].copy_from_slice(&entries_lba.to_le_bytes());
            h[80..84].copy_from_slice(&128u32.to_le_bytes());
            h[84..88].copy_from_slice(&128u32.to_le_bytes());
            h[88..92].copy_from_slice(&crc32(&[&entries]).to_le_bytes());
            let crc = crc32(&[&h]);
            h[16..20].copy_from_slice(&crc.to_le_bytes());
            d[lba as usize * sector..lba as usize * sector + 92].copy_from_slice(&h);
            d[entries_lba as usize * sector..entries_lba as usize * sector + entries.len()].copy_from_slice(&entries);
        }
        d
    }

    fn brief(parts: &[Part]) -> Vec<(u32, u64, u64, &str, &str)> {
        parts.iter().map(|p| (p.number, p.start, p.len, p.purpose, p.name.as_str())).collect()
    }

    #[test]
    fn gpt_tables() {
        let (efi, data) = (GPT_TYPES[0].0, GPT_TYPES[2].0);
        for sector in [512usize, 4096] {
            let s = sector as u64;
            // listed out of order: the data partition comes first on the disk
            let img = gpt_disk(4096, sector, &[(efi, 2048, 2303, "EFI system partition"), (data, 100, 1999, "Basic data partition"), ([0x77; 16], 2304, 2400, "")]);
            let d = raw(img.clone());
            let (scheme, parts) = partitions(&d).unwrap();
            assert_eq!(scheme, Scheme::Gpt);
            assert_eq!(
                brief(&parts),
                vec![
                    (2, 100 * s, 1900 * s, "Basic data partition", "Basic data partition"),
                    (1, 2048 * s, 256 * s, "EFI system partition", "EFI system partition"),
                    (3, 2304 * s, 97 * s, "", "")
                ]
            );
            // the table at the start is damaged: the copy at the end is read
            let mut torn = img.clone();
            torn[sector + 30] ^= 0xFF;
            torn[2 * sector..2 * sector + 4096].fill(0xAB);
            assert_eq!(partitions(&raw(torn)).unwrap().1, parts);
            // and with its header gone altogether
            let mut gone = img;
            gone[sector..2 * sector].fill(0);
            assert_eq!(partitions(&raw(gone)).unwrap().1, parts);
        }
    }

    #[test]
    fn mbr_tables_with_logical_partitions() {
        let mut d = vec![0u8; 3000 * 512];
        put_mbr_entry(&mut d, 0, 0x07, 63, 1000);
        put_mbr_entry(&mut d, 1, 0x0F, 1100, 1800);
        put_mbr_entry(&mut d, 3, 0x82, 2900, 5000);
        // two logical partitions inside the extended one
        let (first, second) = (1100 * 512, 1500 * 512);
        put_mbr_entry(&mut d[first..], 0, 0x83, 1, 300);
        put_mbr_entry(&mut d[first..], 1, 0x05, 400, 600);
        put_mbr_entry(&mut d[second..], 0, 0x8E, 2, 500);
        let (scheme, parts) = partitions(&raw(d.clone())).unwrap();
        assert_eq!(scheme, Scheme::Mbr);
        assert_eq!(
            brief(&parts),
            vec![
                (1, 63 * 512, 1000 * 512, "Windows partition", ""),
                (5, 1101 * 512, 300 * 512, "Linux partition", ""),
                (6, 1502 * 512, 500 * 512, "Linux LVM", ""),
                // cut at the end of the disk
                (4, 2900 * 512, 100 * 512, "Linux swap", "")
            ]
        );
        // a record that points back at itself ends the chain
        put_mbr_entry(&mut d[second..], 1, 0x05, 400, 600);
        assert_eq!(partitions(&raw(d)).unwrap().1.len(), 4);
    }

    #[test]
    fn a_disk_that_is_one_volume_has_no_partitions() {
        // an NTFS boot sector ends like a partition table and has bytes where its entries are
        let mut d = vec![0u8; 200_000];
        d[3..11].copy_from_slice(b"NTFS    ");
        put_mbr_entry(&mut d, 0, 0x07, 63, 100);
        assert_eq!(partitions(&raw(d)).unwrap(), (Scheme::None, vec![]));
        // ext4 on the whole disk, as WSL makes it
        let mut d = vec![0u8; 200_000];
        d[1024 + 0x38..1024 + 0x3A].copy_from_slice(&0xEF53u16.to_le_bytes());
        let disk = raw(d);
        assert_eq!(partitions(&disk).unwrap(), (Scheme::None, vec![]));
        assert_eq!(detect(&Slice { disk: &disk, start: 0, len: disk.size }).unwrap(), Fs::Ext);
        // boot code with a signature but no entry that can be one
        let mut d = vec![0u8; 200_000];
        put_mbr_entry(&mut d, 0, 0x07, 0, 100);
        d[446] = 0x33;
        assert_eq!(partitions(&raw(d)).unwrap().0, Scheme::None);
    }

    #[test]
    fn file_systems_by_their_signatures() {
        let fs = |at: usize, sig: &[u8]| {
            let mut d = vec![0u8; 0x12000];
            d[at..at + sig.len()].copy_from_slice(sig);
            let disk = raw(d);
            detect(&Slice { disk: &disk, start: 0, len: disk.size }).unwrap()
        };
        assert_eq!(fs(3, b"NTFS    "), Fs::Ntfs);
        assert_eq!(fs(3, b"-FVE-FS-"), Fs::BitLocker);
        assert_eq!(fs(3, b"EXFAT   "), Fs::ExFat);
        assert_eq!(fs(3, b"ReFS\0\0\0\0"), Fs::Refs);
        assert_eq!(fs(0, b"XFSB"), Fs::Xfs);
        assert_eq!(fs(0, b"LUKS\xba\xbe"), Fs::Luks);
        assert_eq!(fs(0x10040, b"_BHRfS_M"), Fs::Btrfs);
        assert_eq!(fs(4086, b"SWAPSPACE2"), Fs::Swap);
        assert_eq!(fs(32, b"NXSB"), Fs::Apfs);
        assert_eq!(fs(1024, b"H+"), Fs::Hfs);
        assert_eq!(fs(512, b"LABELONE\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0LVM2 001"), Fs::Lvm);
        assert_eq!(fs(100, b""), Fs::Empty);
        assert_eq!(fs(100, b"x"), Fs::Unknown);
        // FAT: the name of its kind and the boot signature
        let mut d = vec![0u8; 0x12000];
        d[0x52..0x57].copy_from_slice(b"FAT32");
        d[510..512].copy_from_slice(&[0x55, 0xAA]);
        let disk = raw(d);
        assert_eq!(detect(&Slice { disk: &disk, start: 0, len: disk.size }).unwrap(), Fs::Fat);
        // a volume shorter than where signatures are looked for
        let disk = raw(vec![0u8; 3000]);
        assert_eq!(detect(&Slice { disk: &disk, start: 100, len: 2900 }).unwrap(), Fs::Empty);
    }
}
