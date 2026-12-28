//! Command-line benchmarks: `strata --bench C:`, `strata --bench-demo` and
//! `strata --bench-delete DIR [FILES] [--threads N] [--like SRC]`.

use crate::platform::{self, Deleted};
use rayon::prelude::*;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::Instant;
use strata_core::tree::Tree;
use strata_core::{fmt, insights, inventory};

pub fn run(args: &[String]) {
    crate::platform::attach_console();
    if let Some(at) = args.iter().position(|a| a == "--bench-delete") {
        match DeleteArgs::parse(&args[at + 1..]) {
            Ok(a) => {
                if let Err(e) = delete(&a) {
                    println!("--bench-delete: {e}");
                    std::process::exit(1);
                }
            }
            Err(e) => {
                println!("--bench-delete: {e}\n{}", DeleteArgs::USAGE);
                std::process::exit(2);
            }
        }
        return;
    }
    let target = args.iter().skip_while(|a| *a != "--bench").nth(1).cloned();
    if args.iter().any(|a| a == "--bench-demo") {
        let t0 = Instant::now();
        let (t, env) = strata_core::demo::build(42);
        println!("demo tree: {} nodes in {:?}", t.nodes.len(), t0.elapsed());
        let a = insights::analyze(&t, &env);
        println!("insights: {} in {} ms", a.insights.len(), a.ms);
        treemap_bench(&t);
        report(&t, &env);
        return;
    }
    let drives = crate::platform::drives();
    let elevated = crate::platform::is_elevated();
    for d in drives {
        if let Some(tg) = &target {
            if !d.name().eq_ignore_ascii_case(tg.trim_end_matches('\\')) {
                continue;
            }
        } else if d.kind != crate::platform::DriveKind::Fixed {
            continue;
        }
        let prog = strata_core::walk::Progress::default();
        let t0 = Instant::now();
        match crate::platform::scan_drive(&d, elevated, &prog) {
            Ok(t) => {
                let dt = t0.elapsed();
                let r = t.node(t.root);
                println!(
                    "{} {} {:?}: {} files, {} used, {} records, {} read, {:?} total (scan {} ms)",
                    d.name(),
                    d.fs,
                    t.info.method,
                    fmt::count(r.files as u64),
                    fmt::size(t.used()),
                    fmt::count(t.info.records),
                    fmt::size(t.info.bytes_read),
                    dt,
                    t.info.scan_ms
                );
                let diag = &t.info.diag;
                let ms = |p: Option<u64>| p.map_or("-".to_string(), |ms| format!("{ms} ms"));
                println!("  read {}, parse {}, assemble {}", ms(diag.phases.read), ms(diag.phases.parse), ms(diag.phases.assemble));
                if let Some(f) = &diag.fallback {
                    println!("  walked, as the file table could not be read ({:?}): {}", f.step, f.cause.message);
                }
                for u in &diag.unread {
                    println!("  {} not opened: {}, e.g. {}", fmt::count_of(u.count, "folder", "folders"), u.cause.message, u.examples.join(", "));
                }
                let env = insights::Env {
                    now: fmt::now_minutes(),
                    min_bytes: 64 << 20,
                    ram_bytes: crate::platform::ram_bytes(),
                    user: crate::platform::user_name(),
                    wsl: crate::platform::wsl_distros(),
                    windows: crate::platform::running_windows(),
                    large_file: 1 << 30,
                    ..Default::default()
                };
                let a = insights::analyze(&t, &env);
                println!("  insights: {} in {} ms", a.insights.len(), a.ms);
                for i in a.insights.iter().take(12) {
                    println!("   - [{:?}] {} {}", i.safety, i.title, fmt::size(i.bytes));
                }
                report(&t, &env);
            }
            Err(e) => println!("{}: {e}", d.name()),
        }
    }
}

/// Treemap pictures of the demo C: at 1600×700: a first picture (with the
/// per-tree type and age caches warm), a new colouring on the same geometry,
/// and a filter change (paint only).
fn treemap_bench(t: &strata_core::tree::Tree) {
    use crate::treemap::{render, ColorMode, Params};
    use std::sync::Arc;
    let t0 = Instant::now();
    let dom = Arc::new(t.dominant_kinds());
    let t1 = Instant::now();
    let dom_age = Arc::new(t.dominant_ages(strata_core::demo::NOW));
    let t2 = Instant::now();
    let kinds = Arc::new(t.kinds_below());
    println!("treemap caches: types {:.1} ms, ages {:.1} ms, types below {:.1} ms", (t1 - t0).as_secs_f64() * 1e3, (t2 - t1).as_secs_f64() * 1e3, t2.elapsed().as_secs_f64() * 1e3);
    let ms = |t: Instant| t.elapsed().as_secs_f64() * 1e3;
    for levels in [3u8, 0] {
        for mode in [ColorMode::Type, ColorMode::Age, ColorMode::Cleanup] {
            let p = Params {
                mode,
                now: strata_core::demo::NOW,
                cleanup: Arc::new(Default::default()),
                excluded: Arc::new(Default::default()),
                highlight: None,
                kind_filter: None,
                iso: None,
                show_free: false,
                levels,
                ppp: 1.0,
                pal: crate::theme::Pal::new(true, None),
            };
            let (gk, sk) = ((0, false, levels, 0), (mode, 0, 0, 0));
            let da = Some(dom_age.clone());
            let t0 = Instant::now();
            let r = render(t, t.root, 1600, 700, &p, gk, sk, None, Some(dom.clone()), da.clone(), None, None);
            let fresh = ms(t0);
            let prev = Arc::new(r.layout);
            let t0 = Instant::now();
            let r2 = render(t, t.root, 1600, 700, &p, gk, (mode, 1, 0, 0), Some(prev.clone()), Some(dom.clone()), da.clone(), None, r.totals.clone());
            let reshade = ms(t0);
            let prev2 = Arc::new(r2.layout);
            let t0 = Instant::now();
            render(
                t,
                t.root,
                1600,
                700,
                &Params { kind_filter: Some(strata_core::kind::Kind::Binary), ..p },
                gk,
                (mode, 1, 0, 0),
                Some(prev2),
                Some(dom.clone()),
                da,
                Some(kinds.clone()),
                r2.totals.clone(),
            );
            let paint = ms(t0);
            // the hover card's composition, worked out on the UI thread when the tile changes
            let (excl, flagged) = (Default::default(), Default::default());
            let lens = match mode {
                ColorMode::Type => strata_core::treemap::Lens::Type { dom: &dom },
                ColorMode::Age => strata_core::treemap::Lens::Age { dom: &dom, dom_age: &dom_age },
                ColorMode::Cleanup => strata_core::treemap::Lens::Cleanup { dom: &dom, flagged: &flagged, excluded: &excl },
            };
            let card = (1..prev.items.len())
                .map(|i| {
                    let t0 = Instant::now();
                    strata_core::treemap::composition(t, &prev.geo, &prev.shade, &lens, i, 256, 20_000);
                    ms(t0)
                })
                .fold(0.0, f64::max);
            println!(
                "treemap 1600x700 levels {} {:?}: {} items, {:.1} ms, new colouring {:.1} ms, paint only {:.1} ms, card at most {:.2} ms",
                if levels == 0 { "all".to_string() } else { levels.to_string() },
                mode,
                prev.items.len(),
                fresh,
                reshade,
                paint,
                card
            );
        }
    }
}
/// Times what a drive report costs: an analysis that keeps every match, then the inventory.
fn report(t: &Tree, env: &insights::Env) {
    let a = insights::analyze(t, &insights::Env { min_bytes: 1, excluded: Vec::new(), ..env.clone() });
    let t0 = Instant::now();
    let inv = inventory::inventory(t, t.root, &a, &inventory::Limits::default(), env.now, &mut inventory::Anon::new(false));
    let ms = t0.elapsed().as_millis();
    let size = serde_json::to_string(&inv).map_or(0, |s| s.len() as u64);
    println!("  inventory: {ms} ms (analysis of every size {} ms), {} unexplained of {}, report {}", a.ms, fmt::size(inv.unexplained), fmt::size(inv.bytes), fmt::size(size));
}

/// `--bench-delete DIR [FILES] [--threads N] [--like SRC]`.
#[derive(Debug, PartialEq)]
struct DeleteArgs {
    dir: String,
    /// Files per run: 100,000 in the synthetic tree; all of SRC with `--like`.
    files: Option<usize>,
    threads: Option<usize>,
    like: Option<String>,
}

impl DeleteArgs {
    const USAGE: &str = "usage: strata --bench-delete DIR [FILES] [--threads N] [--like SRC]";

    /// The arguments after `--bench-delete`; the app's own switches are let
    /// through, any other is refused (a typo must not turn a value into FILES).
    fn parse(a: &[String]) -> Result<DeleteArgs, String> {
        let dir = match a.first() {
            Some(d) if !d.starts_with("--") => d.clone(),
            _ => return Err("DIR is missing".into()),
        };
        let mut r = DeleteArgs { dir, files: None, threads: None, like: None };
        let mut it = a[1..].iter();
        while let Some(x) = it.next() {
            match x.as_str() {
                "--threads" => r.threads = Some(it.next().and_then(|n| number(n)).filter(|n| (1..=256).contains(n)).ok_or("--threads takes a count from 1 to 256")?),
                "--like" => r.like = Some(it.next().filter(|s| !s.starts_with("--")).ok_or("--like takes a folder")?.clone()),
                "--elevated" | "--no-elevate" | "--no-scan" | "--demo" => {}
                s if s.starts_with("--") => return Err(format!("unknown option \"{s}\"")),
                s => {
                    let n = number(s).filter(|n| (1..=2_000_000).contains(n)).ok_or_else(|| format!("FILES is a count from 1 to 2,000,000, not \"{s}\""))?;
                    if r.files.replace(n).is_some() {
                        return Err("FILES is given twice".into());
                    }
                }
            }
        }
        Ok(r)
    }
}

/// A count; digit groups may be split by `_` or `,`.
fn number(s: &str) -> Option<usize> {
    let d: String = s.chars().filter(|c| !matches!(c, '_' | ',')).collect();
    if d.is_empty() || !d.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    d.parse().ok()
}

/// A folder tree to build: the folders, each after the one it is in, and the
/// files with their size and read-only bit; paths below the tree's root.
#[derive(Debug, Default, PartialEq)]
struct Shape {
    folders: Vec<PathBuf>,
    files: Vec<(PathBuf, u64, bool)>,
}

impl Shape {
    fn bytes(&self) -> u64 {
        self.files.iter().map(|f| f.1).sum()
    }

    /// Builds the tree at `at`, which must not exist yet: the folders a level
    /// at a time, then the files, all in parallel.
    fn build(&self, at: &Path) -> std::io::Result<()> {
        std::fs::create_dir(at)?;
        let mut levels: Vec<Vec<&PathBuf>> = Vec::new();
        for f in &self.folders {
            let d = f.components().count().max(1);
            if levels.len() < d {
                levels.resize_with(d, Vec::new);
            }
            levels[d - 1].push(f);
        }
        for l in &levels {
            l.par_iter().try_for_each(|f| std::fs::create_dir(at.join(f)))?;
        }
        self.files.par_iter().try_for_each(|(p, len, ro)| {
            let f = std::fs::OpenOptions::new().write(true).create_new(true).open(at.join(p))?;
            // a size without data: quick to build, and deleted like any other file
            if *len > 0 {
                f.set_len(*len)?;
            }
            if *ro {
                let mut m = f.metadata()?.permissions();
                m.set_readonly(true);
                f.set_permissions(m)?;
            }
            Ok(())
        })
    }
}

/// xorshift64: the same tree on every machine.
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n
    }

    /// `lo..=hi`.
    fn range(&mut self, lo: usize, hi: usize) -> usize {
        lo + self.below((hi - lo + 1) as u64) as usize
    }
}

const WORDS: [&str; 16] =
    ["react", "lodash", "babel-core", "esbuild", "typescript", "eslint", "webpack", "chalk", "debug", "semver", "postcss", "rollup", "jest", "vite", "zod", "axios"];
const STEMS: [&str; 12] = ["index", "utils", "core", "parse", "types", "helpers", "client", "server", "config", "runtime", "compat", "main"];
const EXTS: [&str; 8] = [".js", ".d.ts", ".js.map", ".mjs", ".cjs", ".json", ".ts", ".md"];
const SUBS: [&str; 4] = ["internal", "esm", "cjs", "utils"];

/// Puts the synthetic tree together.
struct Gen {
    rng: Rng,
    shape: Shape,
}

impl Gen {
    fn folder(&mut self, p: &Path) {
        self.shape.folders.push(p.to_path_buf());
    }

    /// Half under 1 KB, 40% up to 8 KB, the rest up to 64 KB; 1 in 100 read-only.
    fn file(&mut self, p: PathBuf) {
        let size = match self.rng.below(100) {
            0..50 => self.rng.below(1 << 10),
            50..90 => (1 << 10) + self.rng.below(7 << 10),
            _ => (8 << 10) + self.rng.below(56 << 10),
        };
        let ro = self.rng.below(100) == 0;
        self.shape.files.push((p, size, ro));
    }

    /// `total` split by the weights: each part rounded down, what is short
    /// handed out one at a time from the first.
    fn split(total: usize, w: &[u64]) -> Vec<usize> {
        let sum: u64 = w.iter().sum();
        let mut parts: Vec<usize> = w.iter().map(|&x| (total as u64 * x / sum) as usize).collect();
        let short = total - parts.iter().sum::<usize>();
        for p in parts.iter_mut().take(short) {
            *p += 1;
        }
        parts
    }

    /// Package weights: some are 32 times the size of others.
    fn weights(&mut self, n: usize) -> Vec<u64> {
        (0..n).map(|_| 1 << self.rng.below(6)).collect()
    }

    /// A package of `n` files at `dir`: manifest, readme and license, the
    /// rest in `lib`, `dist` and `src`.
    fn package(&mut self, dir: &Path, n: usize) {
        self.folder(dir);
        for name in ["package.json", "README.md", "LICENSE"].into_iter().take(n) {
            self.file(dir.join(name));
        }
        // lib, dist and src as far as there are files for them
        let rest = n.saturating_sub(3);
        let w: Vec<u64> = (0..(rest / 8).clamp(1, 3)).map(|_| 1 + self.rng.below(4)).collect();
        for (name, k) in ["lib", "dist", "src"].into_iter().zip(Self::split(rest, &w)) {
            if k > 0 {
                self.subtree(&dir.join(name), k, 1);
            }
        }
    }

    /// `n` files: 2 to 12 in `dir`, the rest in 1 to 4 subfolders of at
    /// least 6, at most 6 deep.
    fn subtree(&mut self, dir: &Path, n: usize, depth: usize) {
        self.folder(dir);
        let mut here = if depth >= 6 { n } else { self.rng.range(2, 12).min(n) };
        let subs = (1 + self.rng.below(4) as usize).min((n - here) / 6);
        if subs == 0 {
            here = n;
        }
        for k in 0..here {
            let name = format!("{}{k}{}", STEMS[self.rng.below(12) as usize], EXTS[self.rng.below(8) as usize]);
            self.file(dir.join(name));
        }
        if subs > 0 {
            let w: Vec<u64> = (0..subs).map(|_| 1 + self.rng.below(4)).collect();
            for (k, m) in Self::split(n - here, &w).into_iter().enumerate() {
                if m > 0 {
                    self.subtree(&dir.join(SUBS[k]), m, depth + 1);
                }
            }
        }
    }
}

/// A node_modules of `files` files, the same on every machine. About 65% are
/// in `.pnpm\<name>@<version>\node_modules\<name>` (the one big child of a
/// pnpm install), the rest in hoisted packages and in @scope folders of 5 to
/// 15 packages (about 300 and 20 at 100,000 files). Folders hold 2 to 12
/// files: about one folder per 6 files, as in a real one.
fn synthetic(files: usize) -> Shape {
    let mut g = Gen { rng: Rng(0x9E37_79B9_7F4A_7C15), shape: Shape::default() };
    let store = files * 65 / 100;
    let rest = files - store;
    if store > 0 {
        let pnpm = PathBuf::from(".pnpm");
        g.folder(&pnpm);
        let w = g.weights((store / 65).max(1));
        for (i, n) in Gen::split(store, &w).into_iter().enumerate() {
            let name = format!("{}-{i}", WORDS[i % WORDS.len()]);
            let ver = format!("{}.{}.{}", g.rng.below(20), g.rng.below(40), g.rng.below(30));
            let at = pnpm.join(format!("{name}@{ver}"));
            g.folder(&at);
            g.folder(&at.join("node_modules"));
            g.package(&at.join("node_modules").join(&name), n);
        }
    }
    // packages of about 70 files, two in five of them in scopes
    let pkgs = (rest / 70).max(1);
    let mut scopes = Vec::new();
    let mut scoped = 0;
    while scoped < pkgs * 2 / 5 {
        let k = g.rng.range(5, 15).min(pkgs * 2 / 5 - scoped);
        scopes.push(k);
        scoped += k;
    }
    let w = g.weights(pkgs);
    let mut sizes = Gen::split(rest, &w).into_iter();
    for (s, &k) in scopes.iter().enumerate() {
        let scope = PathBuf::from(format!("@{}-{s}", WORDS[(s * 7) % WORDS.len()]));
        g.folder(&scope);
        for i in 0..k {
            let n = sizes.next().unwrap_or(0);
            g.package(&scope.join(format!("{}-{i}", WORDS[(s + i) % WORDS.len()])), n);
        }
    }
    for (i, n) in sizes.enumerate() {
        g.package(Path::new(&format!("{}-{i}", WORDS[(i * 5) % WORDS.len()])), n);
    }
    g.shape
}

/// The shape of the real folder `src`: names, nesting and read-only bits as
/// they are, sizes capped at 64 KB, at most `max` files. `src` is only
/// listed; links and other reparse points in it are left out, never
/// followed. Also says how many folders in it could not be listed.
fn like(src: &Path, max: usize) -> std::io::Result<(Shape, usize)> {
    if !std::fs::symlink_metadata(src)?.is_dir() {
        return Err(std::io::Error::other("not a folder"));
    }
    std::fs::read_dir(src)?;
    let mut shape = Shape::default();
    let mut unread = 0;
    let mut todo = vec![PathBuf::new()];
    while let Some(rel) = todo.pop() {
        let Ok(list) = std::fs::read_dir(src.join(&rel)) else {
            unread += 1;
            continue;
        };
        for e in list.flatten() {
            let Ok(m) = e.metadata() else { continue };
            if is_link(&m) {
                continue;
            }
            let p = rel.join(e.file_name());
            if m.is_dir() {
                shape.folders.push(p.clone());
                todo.push(p);
            } else if shape.files.len() < max {
                shape.files.push((p, m.len().min(64 << 10), m.permissions().readonly()));
            } else {
                return Ok((shape, unread));
            }
        }
    }
    Ok((shape, unread))
}

/// A link or another reparse point (from the metadata of the entry itself).
fn is_link(m: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        m.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        m.file_type().is_symlink()
    }
}

/// Files (and links) left at or below `p`; None when it is gone.
fn files_in(p: &Path) -> Option<usize> {
    if !std::fs::symlink_metadata(p).ok()?.is_dir() {
        return Some(1);
    }
    let mut n = 0;
    let mut todo = vec![p.to_path_buf()];
    while let Some(d) = todo.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            match e.file_type() {
                Ok(t) if t.is_dir() => todo.push(e.path()),
                _ => n += 1,
            }
        }
    }
    Some(n)
}

/// One timed run.
#[derive(Debug)]
struct Run {
    label: String,
    built: f64,
    took: f64,
    /// Files left and the first error, when not all went.
    left: Option<(usize, String)>,
}

impl Run {
    /// Its line in the output, for a tree of `files` files.
    fn line(&self, files: usize) -> String {
        let (label, built, took) = (&self.label, self.built, self.took);
        match &self.left {
            None => format!("{label:<44} built in {built:>5.1} s, deleted in {took:>5.1} s, {:>7} files/s", fmt::count((files as f64 / took.max(1e-6)) as u64)),
            Some((n, e)) => format!("{label:<44} built in {built:>5.1} s, stopped after {took:.1} s: {e}; {} left", fmt::count_of(*n as u64, "file", "files")),
        }
    }
}

/// One way to delete a folder tree; Err with the first error.
type Way<'a> = Box<dyn Fn(&Path) -> Result<(), String> + 'a>;

/// Deletes `p` with the current engine on `pool`.
fn ours(pool: &rayon::ThreadPool, p: &Path) -> Result<(), String> {
    let path = p.to_str().ok_or("not a Unicode path")?.to_string();
    match platform::delete_permanent_on(pool, &[path], &[], &AtomicBool::new(false), &|_| None, &|_| {}, &|_, _| {}).pop() {
        Some(Deleted::Done) => Ok(()),
        Some(Deleted::Failed(e) | Deleted::Moved(e) | Deleted::Stopped(Some(e)) | Deleted::Kept(e)) => Err(e),
        Some(Deleted::Gone) => Err("not found".into()),
        _ => Err("not started".into()),
    }
}

/// Strata 1.1: the direct children in parallel, each with `remove_dir_all`
/// (one thread for all of a child), then the emptied folder.
fn v11(p: &Path) -> Result<(), String> {
    let kids: Vec<PathBuf> = std::fs::read_dir(p).and_then(|l| l.map(|e| e.map(|e| e.path())).collect()).map_err(|e| e.to_string())?;
    let errs: Vec<String> = kids
        .par_iter()
        .filter_map(|c| {
            let r = match std::fs::symlink_metadata(c) {
                Ok(m) if m.is_dir() => std::fs::remove_dir_all(c),
                Ok(_) => std::fs::remove_file(c),
                Err(e) => Err(e),
            };
            r.err().map(|e| e.to_string())
        })
        .collect();
    match errs.into_iter().next() {
        Some(e) => Err(e),
        None => std::fs::remove_dir(p).map_err(|e| e.to_string()),
    }
}

/// Builds the same tree three times in `DIR\strata-bench-<pid>` and times
/// deleting it with std, the 1.1 way and the current engine. Only ever
/// deletes what it built: that folder must be new.
fn delete(a: &DeleteArgs) -> Result<Vec<Run>, String> {
    let dir = std::fs::canonicalize(&a.dir).map_err(|e| format!("{}: {e}", a.dir))?;
    if !dir.is_dir() {
        return Err(format!("{} is not a folder", a.dir));
    }
    let (shape, name) = match &a.like {
        None => (synthetic(a.files.unwrap_or(100_000)), "synthetic node_modules".to_string()),
        Some(src) => {
            let at = std::fs::canonicalize(src).map_err(|e| format!("{src}: {e}"))?;
            let (shape, unread) = like(&at, a.files.unwrap_or(usize::MAX)).map_err(|e| format!("{src}: {e}"))?;
            if unread > 0 {
                println!("{} in {src} could not be listed and are left out", fmt::count_of(unread as u64, "folder", "folders"));
            }
            (shape, format!("like {src}"))
        }
    };
    let threads = a.threads.unwrap_or_else(platform::delete_threads);
    let pool = platform::new_delete_pool(threads).map_err(|e| e.to_string())?;
    let mine = format!("strata-bench-{}", std::process::id());
    let root = dir.join(&mine);
    std::fs::create_dir(&root).map_err(|e| format!("{}: {e}", root.display()))?;
    println!(
        "{name}: {} in {} ({}) per run, in {}, {}",
        fmt::count_of(shape.files.len() as u64, "file", "files"),
        fmt::count_of(shape.folders.len() as u64, "folder", "folders"),
        fmt::size(shape.bytes()),
        Path::new(&a.dir).join(&mine).display(),
        fmt::count_of(threads as u64, "delete thread", "delete threads")
    );
    let ways: [(String, Way<'_>); 3] = [
        ("std::fs::remove_dir_all, one thread".into(), Box::new(|p: &Path| std::fs::remove_dir_all(p).map_err(|e| e.to_string()))),
        ("Strata 1.1, direct children in parallel".into(), Box::new(|p: &Path| pool.install(|| v11(p)))),
        (format!("Strata, every folder, {}", fmt::count_of(threads as u64, "thread", "threads")), Box::new(|p: &Path| ours(&pool, p))),
    ];
    let mut runs = Vec::new();
    let mut res = Ok(());
    for (k, (label, way)) in ways.iter().enumerate() {
        println!("building run {} of 3…", k + 1);
        let at = root.join((k + 1).to_string());
        let tree = at.join("node_modules");
        let t = Instant::now();
        if let Err(e) = std::fs::create_dir(&at).and_then(|_| shape.build(&tree)) {
            res = Err(format!("building {}: {e}", tree.display()));
            break;
        }
        let built = t.elapsed().as_secs_f64();
        let t = Instant::now();
        let r = way(&tree);
        let took = t.elapsed().as_secs_f64();
        let left = files_in(&tree).map(|n| (n, r.err().unwrap_or_else(|| "not all deleted".into())));
        let run = Run { label: label.clone(), built, took, left };
        println!("{}", run.line(shape.files.len()));
        runs.push(run);
        // what stayed goes with the current engine, which clears read-only
        if let Err(e) = ours(&pool, &at) {
            res = Err(format!("removing {}: {e}", at.display()));
            break;
        }
    }
    if let Err(e) = ours(&pool, &root) {
        println!("could not remove {}: {e}", root.display());
    }
    res.map(|_| runs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bench_delete_takes_its_arguments() {
        let p = |s: &[&str]| DeleteArgs::parse(&s.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(p(&["D:\\x"]), Ok(DeleteArgs { dir: "D:\\x".into(), files: None, threads: None, like: None }));
        assert_eq!(
            p(&["D:\\x", "50_000", "--threads", "8", "--like", "C:\\p\\node_modules", "--no-elevate"]),
            Ok(DeleteArgs { dir: "D:\\x".into(), files: Some(50_000), threads: Some(8), like: Some("C:\\p\\node_modules".into()) })
        );
        assert_eq!(p(&["D:\\x", "--threads", "1", "1,000"]).map(|a| (a.files, a.threads)), Ok((Some(1000), Some(1))));
        assert!(p(&[]).is_err());
        assert!(p(&["--threads", "4"]).is_err());
        assert!(p(&["D:\\x", "--threads"]).is_err());
        assert!(p(&["D:\\x", "--threads", "0"]).is_err());
        assert!(p(&["D:\\x", "--like"]).is_err());
        assert!(p(&["D:\\x", "--like", "--threads", "2"]).is_err());
        assert!(p(&["D:\\x", "lots"]).is_err());
        assert!(p(&["D:\\x", "0"]).is_err());
        assert!(p(&["D:\\x", "2_000_001"]).is_err());
        assert!(p(&["D:\\x", "10", "20"]).is_err());
        // a mistyped switch is refused, not skipped with its value taken for FILES
        assert_eq!(p(&["D:\\x", "--thread", "8"]), Err("unknown option \"--thread\"".into()));
        assert!(p(&["D:\\x", "--like=C:\\p"]).is_err());
    }

    #[test]
    fn the_synthetic_tree_is_shaped_like_node_modules() {
        for n in [1, 7, 100, 1000, 100_000] {
            let s = synthetic(n);
            assert_eq!(s.files.len(), n, "{n} files");
            // every folder after the one it is in, nothing twice
            let mut seen = rustc_hash::FxHashSet::default();
            for p in s.folders.iter().chain(s.files.iter().map(|f| &f.0)) {
                assert!(p.parent().is_none_or(|up| up.as_os_str().is_empty() || seen.contains(up)), "{p:?}");
                assert!(seen.insert(p.clone()), "{p:?}");
            }
        }
        let s = synthetic(100_000);
        assert_eq!(s, synthetic(100_000));
        let n = s.files.len() as f64;
        let per_folder = n / s.folders.len() as f64;
        assert!((4.5..8.0).contains(&per_folder), "{per_folder} files per folder");
        assert_eq!(s.files.iter().filter(|f| f.0.starts_with(".pnpm")).count(), 65_000);
        let ro = s.files.iter().filter(|f| f.2).count() as f64 / n;
        assert!((0.005..0.015).contains(&ro), "{ro} read-only");
        let small = s.files.iter().filter(|f| f.1 < 1 << 10).count() as f64 / n;
        assert!((0.45..0.55).contains(&small), "{small} under 1 KB");
        assert!(s.files.iter().all(|f| f.1 < 64 << 10));
        let top: Vec<&PathBuf> = s.folders.iter().filter(|f| f.components().count() == 1).collect();
        let scopes = top.iter().filter(|f| f.to_string_lossy().starts_with('@')).count();
        let hoisted = top.len() - scopes - 1;
        assert!((15..=30).contains(&scopes) && (250..=350).contains(&hoisted), "{scopes} scopes, {hoisted} hoisted");
        assert!(s.folders.iter().map(|f| f.components().count()).max() >= Some(10));
    }

    #[test]
    fn a_run_prints_its_rate_or_what_stayed() {
        let r = Run { label: "std".into(), built: 1.5, took: 2.0, left: None };
        assert_eq!(r.line(50_000), format!("{:<44} built in   1.5 s, deleted in   2.0 s,  25,000 files/s", "std"));
        let r = Run { left: Some((3, "Access is denied. (os error 5)".into())), ..r };
        assert!(r.line(50_000).ends_with("built in   1.5 s, stopped after 2.0 s: Access is denied. (os error 5); 3 files left"));
    }

    #[test]
    fn like_copies_names_nesting_and_read_only() {
        let base = std::env::temp_dir().join(format!("strata-like-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        // a path below a folder, the same on every system
        let rel = |s: &str| s.split('/').collect::<PathBuf>();
        let src = base.join("src");
        std::fs::create_dir_all(src.join(rel("a/b"))).unwrap();
        std::fs::create_dir_all(src.join("empty")).unwrap();
        std::fs::write(src.join("top.json"), b"{}").unwrap();
        std::fs::write(src.join(rel("a/b/big.bin")), vec![1u8; 100 << 10]).unwrap();
        std::fs::write(src.join(rel("a/ro.txt")), b"x").unwrap();
        let mut m = std::fs::metadata(src.join(rel("a/ro.txt"))).unwrap().permissions();
        m.set_readonly(true);
        std::fs::set_permissions(src.join(rel("a/ro.txt")), m).unwrap();
        let (mut s, unread) = like(&src, usize::MAX).unwrap();
        s.folders.sort();
        s.files.sort();
        assert_eq!(unread, 0);
        assert_eq!(s.folders, [rel("a"), rel("a/b"), rel("empty")]);
        assert_eq!(s.files, [(rel("a/b/big.bin"), 64 << 10, false), (rel("a/ro.txt"), 1, true), (rel("top.json"), 2, false)]);
        assert_eq!(like(&src, 2).unwrap().0.files.len(), 2);
        assert!(like(&src.join("top.json"), 10).is_err());
        // the copy is built as listed; the original is only read
        let copy = base.join("copy");
        s.build(&copy).unwrap();
        assert_eq!(files_in(&copy), Some(3));
        assert!(copy.join("empty").is_dir());
        assert_eq!(std::fs::metadata(copy.join(rel("a/b/big.bin"))).unwrap().len(), 64 << 10);
        assert!(std::fs::metadata(copy.join(rel("a/ro.txt"))).unwrap().permissions().readonly());
        assert_eq!(std::fs::read(src.join(rel("a/b/big.bin"))).unwrap(), vec![1u8; 100 << 10]);
        assert!(ours(platform::delete_pool(), &base).is_ok());
    }

    #[test]
    fn bench_delete_deletes_only_what_it_built() {
        let base = std::env::temp_dir().join(format!("strata-benchdel-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        std::fs::write(base.join("keep.txt"), b"x").unwrap();
        let a = DeleteArgs { dir: base.to_string_lossy().into_owned(), files: Some(400), threads: Some(3), like: None };
        let runs = delete(&a).unwrap();
        assert_eq!(runs.len(), 3);
        assert!(runs.iter().all(|r| r.built >= 0.0 && r.took >= 0.0 && !r.label.is_empty()));
        // std and the 1.1 way may leave the read-only files under wine; the current engine never does
        assert!(runs[2].left.is_none(), "{:?}", runs[2]);
        let names: Vec<_> = std::fs::read_dir(&base).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names, ["keep.txt"]);
        // a folder of the same name is never taken over
        let mine = base.join(format!("strata-bench-{}", std::process::id()));
        std::fs::create_dir(&mine).unwrap();
        std::fs::write(mine.join("precious.txt"), b"x").unwrap();
        assert!(delete(&a).is_err());
        assert!(mine.join("precious.txt").exists());
        assert!(delete(&DeleteArgs { dir: base.join("missing").to_string_lossy().into_owned(), ..a }).is_err());
        let _ = std::fs::remove_dir_all(&base);
    }
}
