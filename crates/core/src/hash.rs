//! File fingerprints for duplicate detection, identical on Windows and inside
//! WSL so files can be matched across the virtual disk boundary.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};

pub const SAMPLE: usize = 64 * 1024;

/// Hash of size plus three 64 KiB samples (start, middle, end).
pub fn partial(path: &std::path::Path) -> io::Result<u128> {
    let mut f = File::open(path)?;
    let len = f.metadata()?.len();
    partial_of(&mut f, len)
}

pub fn partial_of<R: Read + Seek>(f: &mut R, len: u64) -> io::Result<u128> {
    let mut h = xxhash_rust::xxh3::Xxh3::new();
    h.update(&len.to_le_bytes());
    let mut buf = vec![0u8; SAMPLE];
    let offsets: [u64; 3] = if len <= (SAMPLE as u64) * 3 { [0, u64::MAX, u64::MAX] } else { [0, len / 2 - SAMPLE as u64 / 2, len - SAMPLE as u64] };
    for off in offsets {
        if off == u64::MAX {
            continue;
        }
        f.seek(SeekFrom::Start(off))?;
        let want = if len <= (SAMPLE as u64) * 3 { len as usize } else { SAMPLE };
        let mut got = 0;
        let mut big;
        let dst: &mut [u8] = if want > buf.len() {
            big = vec![0u8; want];
            &mut big
        } else {
            &mut buf[..want]
        };
        while got < want {
            let n = f.read(&mut dst[got..])?;
            if n == 0 {
                break;
            }
            got += n;
        }
        h.update(&dst[..got]);
    }
    Ok(h.digest128())
}

/// Full-content BLAKE3 hash.
pub fn full(path: &std::path::Path) -> io::Result<[u8; 32]> {
    let mut f = File::open(path)?;
    let mut h = blake3::Hasher::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(*h.finalize().as_bytes())
}

pub fn hex(b: &[u8]) -> String {
    let mut s = String::with_capacity(b.len() * 2);
    for x in b {
        s.push_str(&format!("{x:02x}"));
    }
    s
}
