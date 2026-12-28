//! Compact binary stream of a tree: used by the WSL helper to ship a Linux
//! filesystem scan to the Windows app (and for saved scans).

use crate::tree::{flags, Tree, TreeBuilder, NONE};
use serde::{Deserialize, Serialize};
use std::io::{self, Read, Write};

pub const MAGIC: &[u8; 8] = b"STRATAW1";

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct MountInfo {
    pub path: String,
    pub fs: String,
    pub source: String,
    pub total: u64,
    pub free: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct HelperInfo {
    pub distro: String,
    pub os_name: String,
    pub kernel: String,
    pub root_path: String,
    pub fs_type: String,
    pub fs_source: String,
    pub total_bytes: u64,
    pub free_bytes: u64,
    pub avail_bytes: u64,
    pub used_bytes: u64,
    pub scan_ms: u64,
    pub files: u64,
    pub dirs: u64,
    pub errors: u64,
    /// The folders `errors` counts, by error.
    #[serde(default)]
    pub unread: Vec<crate::diag::Unread>,
    pub nodes: u64,
    pub mounts: Vec<MountInfo>,
    pub homes: Vec<String>,
    pub has_docker: bool,
    pub has_systemd: bool,
    pub fstrim_timer: bool,
    pub helper_version: String,
}

fn put_varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

struct Cursor<'a> {
    b: &'a [u8],
    p: usize,
}

impl<'a> Cursor<'a> {
    fn varint(&mut self) -> io::Result<u64> {
        let mut v = 0u64;
        let mut shift = 0;
        loop {
            let byte = *self.b.get(self.p).ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "truncated"))?;
            self.p += 1;
            v |= ((byte & 0x7F) as u64) << shift;
            if byte & 0x80 == 0 {
                return Ok(v);
            }
            shift += 7;
            if shift > 63 {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "varint overflow"));
            }
        }
    }
    fn bytes(&mut self, n: usize) -> io::Result<&'a [u8]> {
        let b: &'a [u8] = self.b;
        if self.p + n > b.len() {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "truncated"));
        }
        let s = &b[self.p..self.p + n];
        self.p += n;
        Ok(s)
    }
}

/// Serializes `tree` (node order, parents before children).
pub fn encode<W: Write>(tree: &Tree, info: &HelperInfo, w: &mut W) -> io::Result<()> {
    let hdr = serde_json::to_vec(info).map_err(io::Error::other)?;
    w.write_all(MAGIC)?;
    w.write_all(&(hdr.len() as u32).to_le_bytes())?;
    w.write_all(&hdr)?;
    let mut enc = lz4_flex::frame::FrameEncoder::new(w);
    let mut buf = Vec::with_capacity(1 << 20);
    // Map ids so only live nodes are written, root first.
    let order = tree.bfs_order();
    let mut newid = vec![NONE; tree.nodes.len()];
    for (i, &id) in order.iter().enumerate() {
        newid[id as usize] = i as u32;
    }
    put_varint(&mut buf, order.len() as u64);
    for (i, &id) in order.iter().enumerate() {
        let nd = &tree.nodes[id as usize];
        let p = if id == tree.root { 0 } else { i as u64 - newid[nd.parent as usize] as u64 };
        put_varint(&mut buf, p);
        put_varint(&mut buf, (nd.flags & !(flags::LINK_DUP)) as u64);
        let nm = tree.name_bytes(id);
        put_varint(&mut buf, nm.len() as u64);
        buf.extend_from_slice(nm);
        let own_alloc = if nd.is_dir() {
            let kids: u64 = tree.children(id).iter().map(|&c| &tree.nodes[c as usize]).filter(|c| c.flags & flags::NO_TOTALS == 0).map(|c| c.alloc).sum();
            nd.alloc.saturating_sub(kids)
        } else {
            nd.alloc
        };
        put_varint(&mut buf, if nd.is_dir() { 0 } else { nd.size });
        put_varint(&mut buf, own_alloc);
        put_varint(&mut buf, nd.mtime as u64);
        if nd.flags & flags::HARDLINK != 0 {
            // ring identity: smallest member id
            let mut m = id;
            let mut cur = id;
            while let Some(&nx) = tree.links.get(&cur) {
                if nx == id {
                    break;
                }
                m = m.min(nx);
                cur = nx;
            }
            put_varint(&mut buf, m as u64 + 1);
        }
        if buf.len() > (1 << 20) - 1024 {
            enc.write_all(&buf)?;
            buf.clear();
        }
    }
    enc.write_all(&buf)?;
    enc.finish().map_err(io::Error::other)?;
    Ok(())
}

/// Decodes a stream produced by `encode` into a builder plus helper info.
pub fn decode(data: &[u8]) -> io::Result<(TreeBuilder, HelperInfo)> {
    if data.len() < 12 || &data[..8] != MAGIC {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "bad helper stream"));
    }
    let hl = u32::from_le_bytes(data[8..12].try_into().unwrap()) as usize;
    if 12 + hl > data.len() {
        return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "truncated header"));
    }
    let info: HelperInfo = serde_json::from_slice(&data[12..12 + hl]).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let mut dec = lz4_flex::frame::FrameDecoder::new(&data[12 + hl..]);
    let mut body = Vec::with_capacity(data.len() * 3);
    dec.read_to_end(&mut body)?;
    let mut c = Cursor { b: &body, p: 0 };
    let n = c.varint()? as usize;
    let mut b = TreeBuilder::new(false);
    b.nodes.reserve(n);
    b.names.reserve(n * 12);
    for i in 0..n {
        let pd = c.varint()?;
        let fl = c.varint()? as u32;
        let nl = c.varint()? as usize;
        let name = String::from_utf8_lossy(c.bytes(nl)?);
        let size = c.varint()?;
        let alloc = c.varint()?;
        let mtime = c.varint()? as u32;
        let parent = if i == 0 { NONE } else { (i as u64 - pd) as u32 };
        let id = b.push(parent, &name, fl & !flags::IN_USE, size, alloc, mtime);
        if fl & flags::HARDLINK != 0 {
            let k = c.varint()?;
            b.link_keys.push((id, k));
        }
    }
    b.root = 0;
    Ok((b, info))
}
