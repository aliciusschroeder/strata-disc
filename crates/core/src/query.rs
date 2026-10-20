//! Search query language.
//!
//! Space-separated terms, all must match:
//!   `foo`            name contains "foo" (case-insensitive)
//!   `*.mp4` `a*b`    glob on the name
//!   `ext:mp4,mkv`    extension
//!   `type:video`     category (video, image, audio, archive, installer, disk,
//!                    model, code, binary, document, data, database, log, font)
//!   `>1gb` `<10mb`   size on disk
//!   `older:6mo`      not modified for (d, w, mo, y)
//!   `newer:7d`       modified within
//!   `dir:` `file:`   only folders / only files
//!   `path:foo`       full path contains "foo"
//!   `linux:` `win:`  only inside WSL disks / only Windows files
//!   `-term`          exclude matches of term

use crate::insights::glob_match;
use crate::kind::Kind;
use crate::tree::{flags, Tree};
use rayon::prelude::*;

#[derive(Clone, Debug)]
enum Term {
    Contains(Vec<u8>),
    Glob(String),
    Ext(Vec<String>),
    Kind(Vec<Kind>),
    MinSize(u64),
    MaxSize(u64),
    OlderThan(u32),
    NewerThan(u32),
    DirOnly,
    FileOnly,
    Path(String),
    LinuxOnly,
    WinOnly,
    Not(Box<Term>),
}

#[derive(Clone, Debug, Default)]
pub struct Query {
    terms: Vec<Term>,
    pub raw: String,
    /// Terms that could not be understood, with a hint.
    pub errors: Vec<String>,
}

pub const TYPE_NAMES: &str = "video, image, audio, archive, installer, disk, model, code, binary, document, data, database, log, font";

pub fn parse_size(s: &str) -> Option<u64> {
    let s = s.trim().to_ascii_lowercase();
    let num: String = s.chars().take_while(|c| c.is_ascii_digit() || *c == '.').collect();
    let unit = s[num.len()..].trim();
    let n: f64 = num.parse().ok()?;
    let m: f64 = match unit {
        "" | "b" => 1.0,
        "k" | "kb" | "kib" => 1024.0,
        "m" | "mb" | "mib" => 1024.0 * 1024.0,
        "g" | "gb" | "gib" => 1024.0 * 1024.0 * 1024.0,
        "t" | "tb" | "tib" => 1024.0f64.powi(4),
        _ => return None,
    };
    Some((n * m) as u64)
}

pub fn parse_age(s: &str) -> Option<u32> {
    let s = s.trim().to_ascii_lowercase();
    let num: String = s.chars().take_while(|c| c.is_ascii_digit()).collect();
    let n: u32 = num.parse().ok()?;
    let unit = &s[num.len()..];
    let days = match unit {
        "h" => return Some(n * 60),
        "d" | "" => n,
        "w" => n * 7,
        "m" | "mo" => n * 30,
        "y" => n * 365,
        _ => return None,
    };
    Some(days * 1440)
}

fn kind_by_name(s: &str) -> Vec<Kind> {
    let s = s.to_ascii_lowercase();
    let mut v = Vec::new();
    for part in s.split(',') {
        let k = match part {
            "video" | "videos" | "movie" => Kind::Video,
            "image" | "images" | "photo" | "picture" => Kind::Image,
            "audio" | "music" | "sound" => Kind::Audio,
            "archive" | "archives" | "zip" => Kind::Archive,
            "installer" | "installers" | "package" => Kind::Installer,
            "disk" | "vm" | "iso" | "diskimage" => Kind::DiskImage,
            "model" | "models" | "ml" | "weights" => Kind::Model,
            "code" | "source" => Kind::Code,
            "binary" | "bin" | "exe" | "program" => Kind::Binary,
            "doc" | "document" | "documents" => Kind::Document,
            "data" | "dataset" => Kind::Data,
            "db" | "database" => Kind::Database,
            "log" | "logs" | "dump" => Kind::Log,
            "font" | "fonts" => Kind::Font,
            "system" => Kind::System,
            _ => continue,
        };
        v.push(k);
    }
    v
}

fn parse_term(t: &str) -> Result<Option<Term>, String> {
    if let Some(rest) = t.strip_prefix('-') {
        if rest.is_empty() {
            return Ok(None);
        }
        return parse_term(rest).map(|x| x.map(|x| Term::Not(Box::new(x))));
    }
    let lower = t.to_ascii_lowercase();
    if let Some(v) = lower.strip_prefix("ext:") {
        return Ok(Some(Term::Ext(v.split(',').map(|e| e.trim_start_matches('.').to_string()).filter(|e| !e.is_empty()).collect())));
    }
    if let Some(v) = lower.strip_prefix("type:").or_else(|| lower.strip_prefix("kind:")) {
        let k = kind_by_name(v);
        return if k.is_empty() { Err(format!("unknown type \u{201c}{v}\u{201d}; try {TYPE_NAMES}")) } else { Ok(Some(Term::Kind(k))) };
    }
    if let Some(v) = lower.strip_prefix("size:") {
        return parse_term(v);
    }
    if let Some(v) = lower.strip_prefix(">=").or_else(|| lower.strip_prefix('>')) {
        return parse_size(v).map(|n| Some(Term::MinSize(n))).ok_or_else(|| format!("\u{201c}{t}\u{201d} is not a size; try >500mb or >2gb"));
    }
    if let Some(v) = lower.strip_prefix("<=").or_else(|| lower.strip_prefix('<')) {
        return parse_size(v).map(|n| Some(Term::MaxSize(n))).ok_or_else(|| format!("\u{201c}{t}\u{201d} is not a size; try <10mb"));
    }
    if let Some(v) = lower.strip_prefix("older:") {
        return parse_age(v).map(|n| Some(Term::OlderThan(n))).ok_or_else(|| format!("\u{201c}{t}\u{201d}: use days, weeks, months or years, like older:6mo"));
    }
    if let Some(v) = lower.strip_prefix("newer:") {
        return parse_age(v).map(|n| Some(Term::NewerThan(n))).ok_or_else(|| format!("\u{201c}{t}\u{201d}: use days, weeks, months or years, like newer:7d"));
    }
    if lower == "dir:" || lower == "folder:" || lower == "dirs:" || lower == "folders:" {
        return Ok(Some(Term::DirOnly));
    }
    if lower == "file:" || lower == "files:" {
        return Ok(Some(Term::FileOnly));
    }
    if lower == "linux:" || lower == "wsl:" {
        return Ok(Some(Term::LinuxOnly));
    }
    if lower == "win:" || lower == "windows:" {
        return Ok(Some(Term::WinOnly));
    }
    if let Some(v) = lower.strip_prefix("path:") {
        return Ok(Some(Term::Path(v.replace('/', "\\"))));
    }
    if let Some((prefix, _)) = lower.split_once(':') {
        if !prefix.is_empty() && prefix.chars().all(|c| c.is_ascii_alphabetic()) && prefix.len() > 1 {
            return Err(format!("unknown filter \u{201c}{prefix}:\u{201d}; filters are type: ext: older: newer: path: dir: file: linux: win:"));
        }
    }
    if lower.contains('*') || lower.contains('?') {
        return Ok(Some(Term::Glob(lower)));
    }
    if lower.is_empty() {
        return Ok(None);
    }
    Ok(Some(Term::Contains(lower.into_bytes())))
}

impl Query {
    pub fn parse(s: &str) -> Query {
        let mut terms = Vec::new();
        let mut errors = Vec::new();
        for t in s.split_whitespace() {
            match parse_term(t) {
                Ok(Some(x)) => terms.push(x),
                Ok(None) => {}
                Err(e) => errors.push(e),
            }
        }
        // a size filter without dir: means files; otherwise every ancestor folder matches too
        let sized = terms.iter().any(|t| matches!(t, Term::MinSize(_)));
        if sized && !terms.iter().any(|t| matches!(t, Term::DirOnly | Term::FileOnly)) {
            terms.push(Term::FileOnly);
        }
        Query { terms, raw: s.to_string(), errors }
    }

    pub fn is_empty(&self) -> bool {
        self.terms.is_empty()
    }

    fn term_ok(&self, term: &Term, t: &Tree, id: u32, now: u32) -> bool {
        let nd = t.node(id);
        match term {
            Term::Contains(needle) => contains_ci(t.name_bytes(id), needle),
            Term::Glob(g) => glob_match(g, t.name(id)),
            Term::Ext(list) => !nd.is_dir() && list.iter().any(|e| t.ext_str(id) == e),
            Term::Kind(ks) => !nd.is_dir() && ks.contains(&t.kind(id)),
            Term::MinSize(n) => nd.alloc >= *n,
            Term::MaxSize(n) => nd.alloc <= *n,
            Term::OlderThan(m) => nd.mtime != 0 && nd.mtime < now.saturating_sub(*m),
            Term::NewerThan(m) => nd.mtime >= now.saturating_sub(*m),
            Term::DirOnly => nd.is_dir(),
            Term::FileOnly => !nd.is_dir(),
            Term::LinuxOnly => nd.flags & flags::LINUX != 0,
            Term::WinOnly => nd.flags & flags::LINUX == 0,
            Term::Path(p) => {
                if !p.contains('\\') {
                    // a single word: some folder name on the way up contains it, no string building
                    let needle = p.as_bytes();
                    let mut cur = Some(id);
                    while let Some(c) = cur {
                        if contains_ci(t.name_bytes(c), needle) {
                            return true;
                        }
                        cur = t.parent(c);
                    }
                    false
                } else {
                    t.path(id).to_ascii_lowercase().contains(p.as_str())
                }
            }
            Term::Not(inner) => !self.term_ok(inner, t, id, now),
        }
    }

    pub fn matches(&self, t: &Tree, id: u32, now: u32) -> bool {
        // cheap terms first: everything except Path
        for term in &self.terms {
            if matches!(term, Term::Path(_)) {
                continue;
            }
            if !self.term_ok(term, t, id, now) {
                return false;
            }
        }
        for term in &self.terms {
            if matches!(term, Term::Path(_)) && !self.term_ok(term, t, id, now) {
                return false;
            }
        }
        true
    }
}

fn contains_ci(hay: &[u8], needle: &[u8]) -> bool {
    if needle.len() > hay.len() {
        return false;
    }
    if needle.is_empty() {
        return true;
    }
    let first = needle[0];
    let n = hay.len() - needle.len();
    let mut i = 0;
    while i <= n {
        if hay[i].to_ascii_lowercase() == first && hay[i..i + needle.len()].iter().zip(needle).all(|(a, b)| a.to_ascii_lowercase() == *b) {
            return true;
        }
        i += 1;
    }
    false
}

#[derive(Clone, Debug, Default)]
pub struct Results {
    /// Matching nodes sorted by allocated size, capped.
    pub hits: Vec<u32>,
    /// Matches not inside another match (node_modules within node_modules…).
    pub top: Vec<u32>,
    pub total_hits: usize,
    /// Allocated bytes of matches not nested in other matches.
    pub total_bytes: u64,
    pub ms: u64,
}

/// Searches the whole tree in parallel.
pub fn search(t: &Tree, q: &Query, now: u32, cap: usize, cancel: &std::sync::atomic::AtomicU64, gen: u64) -> Results {
    let t0 = std::time::Instant::now();
    let n = t.nodes.len();
    const CH: usize = 1 << 14;
    let mut hits: Vec<u32> = (0..n.div_ceil(CH))
        .into_par_iter()
        .flat_map_iter(|c| {
            let mut v = Vec::new();
            if cancel.load(std::sync::atomic::Ordering::Relaxed) != gen {
                return v.into_iter();
            }
            let s = c * CH;
            let e = (s + CH).min(n);
            for id in s..e {
                let nd = &t.nodes[id];
                if nd.flags & flags::IN_USE == 0 || nd.flags & (flags::DELETED | flags::FREE) != 0 || id as u32 == t.root {
                    continue;
                }
                if q.matches(t, id as u32, now) {
                    v.push(id as u32);
                }
            }
            v.into_iter()
        })
        .collect();
    // Only reachable nodes (skip orphaned copies like a grafted root).
    hits.retain(|&id| t.nodes[id as usize].parent != crate::tree::NONE);
    let total_hits = hits.len();
    // total bytes without double counting nested matches
    let set: rustc_hash::FxHashSet<u32> = if hits.len() < 2_000_000 { hits.iter().copied().collect() } else { Default::default() };
    let mut top: Vec<u32> = hits
        .par_iter()
        .copied()
        .filter(|&id| {
            let mut cur = t.parent(id);
            while let Some(c) = cur {
                if set.contains(&c) {
                    return false;
                }
                cur = t.parent(c);
            }
            true
        })
        .collect();
    let total_bytes: u64 = top.iter().map(|&id| if t.nodes[id as usize].flags & flags::LINK_DUP != 0 { 0 } else { t.nodes[id as usize].alloc }).sum();
    let by_size = |a: &u32, b: &u32| t.nodes[*b as usize].alloc.cmp(&t.nodes[*a as usize].alloc);
    for v in [&mut hits, &mut top] {
        if v.len() > cap {
            v.select_nth_unstable_by(cap, by_size);
            v.truncate(cap);
        }
        v.par_sort_unstable_by(by_size);
    }
    Results { hits, top, total_hits, total_bytes, ms: t0.elapsed().as_millis() as u64 }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parse() {
        assert_eq!(parse_size("1.5gb"), Some(1610612736));
        assert_eq!(parse_age("6mo"), Some(6 * 30 * 1440));
        let q = Query::parse("*.mp4 >1gb older:1y -tmp");
        assert_eq!(q.terms.len(), 5); // plus the implied file:
        assert!(q.errors.is_empty());
        let bad = Query::parse("type:modle >1gb typ:video");
        assert_eq!(bad.errors.len(), 2);
        assert!(contains_ci(b"Node_Modules", b"modules"));
    }
}
