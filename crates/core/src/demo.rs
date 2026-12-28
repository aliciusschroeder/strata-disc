//! Synthetic "Windows 11 + WSL 2 developer machine" used for tests, UI work
//! and the app's --demo mode. Deterministic for a given seed.

use crate::codec::HelperInfo;
use crate::insights::{DockerDf, Env, WslDistro};
use crate::sizecheck::{self, Orphans, SizeCheck, Space};
use crate::tree::{flags, Node, ScanMethod, Tree, TreeBuilder, TreeInfo, NONE};

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn range(&mut self, a: u64, b: u64) -> u64 {
        if b <= a {
            a
        } else {
            a + self.next() % (b - a)
        }
    }
    fn pick<'a>(&mut self, v: &[&'a str]) -> &'a str {
        v[(self.next() % v.len() as u64) as usize]
    }
}

pub const NOW: u32 = 29_335_000; // ~2025-10-11 in minutes since epoch
const DAY: u32 = 1440;
const GB: u64 = 1 << 30;
const MB: u64 = 1 << 20;

struct B {
    b: TreeBuilder,
    r: Rng,
    linux: bool,
    next_key: u64,
    dirs: rustc_hash::FxHashMap<(u32, String), u32>,
    /// The key of each file linked so far: one per file, as a scan gives.
    links: rustc_hash::FxHashMap<u32, u64>,
}

impl B {
    fn dir(&mut self, p: u32, name: &str) -> u32 {
        let key = (p, name.to_ascii_lowercase());
        if let Some(&d) = self.dirs.get(&key) {
            return d;
        }
        let d = self.b.push(p, name, flags::DIR, 0, if self.linux { 4096 } else { 0 }, 0);
        self.dirs.insert(key, d);
        d
    }
    fn path(&mut self, p: u32, path: &str) -> u32 {
        let mut cur = p;
        for c in path.split(['\\', '/']).filter(|c| !c.is_empty()) {
            cur = self.dir(cur, c);
        }
        cur
    }
    fn alloc_of(&self, size: u64) -> u64 {
        if size < 700 && !self.linux {
            0
        } else {
            size.div_ceil(4096) * 4096
        }
    }
    fn file(&mut self, p: u32, name: &str, size: u64, age_days: u32) -> u32 {
        let a = self.alloc_of(size);
        let jitter = (self.r.next() % 1440) as u32;
        self.b.push(p, name, 0, size, a, NOW.saturating_sub(age_days * DAY + jitter))
    }
    fn fl(&mut self, p: u32, name: &str, size: u64, age_days: u32, fl: u32) -> u32 {
        let a = if fl & flags::CLOUD != 0 { 0 } else { self.alloc_of(size) };
        self.b.push(p, name, fl, size, a, NOW.saturating_sub(age_days * DAY))
    }
    fn many(&mut self, p: u32, n: usize, exts: &[&str], min: u64, max: u64, age: (u32, u32)) {
        for i in 0..n {
            let e = self.r.pick(exts);
            let sz = self.r.range(min, max);
            let ag = self.r.range(age.0 as u64, age.1 as u64 + 1) as u32;
            let name = format!("{}{}.{}", self.r.pick(&["index", "util", "core", "main", "lib", "types", "data", "test", "mod", "api", "chunk"]), i, e);
            self.file(p, &name, sz, ag);
        }
    }
    /// Recursive package-like tree of small files totaling roughly `bytes`.
    fn pkgtree(&mut self, p: u32, bytes: u64, files_per_dir: usize, exts: &[&str], age: (u32, u32), depth: u32) {
        let mut left = bytes;
        let mut i = 0;
        while left > 0 {
            let name = format!("{}{}", self.r.pick(&["pkg", "lib", "src", "dist", "esm", "cjs", "node", "core", "utils", "vendor"]), i);
            let d = self.dir(p, &name);
            let chunk = (bytes / 6).max(64 * 1024).min(left);
            if depth > 0 && chunk > 2 * MB {
                self.pkgtree(d, chunk, files_per_dir, exts, age, depth - 1);
            } else {
                let n = files_per_dir.max(1);
                let avg = (chunk / n as u64).max(64);
                self.many(d, n, exts, avg / 3, avg * 2, age);
            }
            left = left.saturating_sub(chunk);
            i += 1;
        }
    }
    fn key(&mut self) -> u64 {
        self.next_key += 1;
        self.next_key
    }
    /// Links `b` to file `a`: a file linked into several places is one ring
    /// of all its links, so deleting some of them frees nothing.
    fn link(&mut self, a: u32, b: u32) {
        let k = match self.links.get(&a) {
            Some(&k) => k,
            None => {
                let k = self.key();
                self.links.insert(a, k);
                self.b.link_keys.push((a, k));
                k
            }
        };
        self.b.link_keys.push((b, k));
        self.b.nodes[a as usize].flags |= flags::HARDLINK;
        self.b.nodes[b as usize].flags |= flags::HARDLINK;
    }
}

fn win_tree(seed: u64) -> (Tree, u32, u32) {
    let mut s = B { b: TreeBuilder::new(true), r: Rng(seed | 1), linux: false, next_key: 1 << 40, dirs: Default::default(), links: Default::default() };
    let root = s.b.push(NONE, "C:", flags::DIR | flags::FS_ROOT, 0, 0, NOW);
    s.b.root = root;
    let sysf = flags::SYSTEM | flags::HIDDEN;
    s.fl(root, "$MFT", 3 * GB + 420 * MB, 0, sysf);
    s.fl(root, "$LogFile", 64 * MB, 0, sysf);
    s.fl(root, "$Secure", 120 * MB, 0, sysf);
    s.fl(root, "$Bitmap", 30 * MB, 0, sysf);
    let ext = s.dir(root, "$Extend");
    s.fl(ext, "$UsnJrnl", 48 * MB, 0, sysf);
    s.fl(root, "pagefile.sys", 19 * GB, 0, sysf);
    s.fl(root, "hiberfil.sys", 25 * GB + 300 * MB, 2, sysf);
    s.fl(root, "swapfile.sys", 16 * MB, 2, sysf);
    s.fl(root, "DumpStack.log.tmp", 8 * 1024, 2, sysf);
    let svi = s.dir(root, "System Volume Information");
    for i in 0..4 {
        s.fl(svi, &format!("{{3808876b-c176-4e48-b7ae-04046e6cc75{i}}}{{3808876b-c176-4e48-b7ae-04046e6cc752}}"), 2 * GB + i * 700 * MB, 20 + i as u32 * 14, sysf);
    }
    let rb = s.path(root, "$Recycle.Bin\\S-1-5-21-3623811015-3361044348-30300820-1001");
    for i in 0..40 {
        let sz = s.r.range(MB, 400 * MB);
        s.file(rb, &format!("$R{:06X}.zip", i * 7919), sz, 10 + i);
    }
    // Windows
    let win = s.dir(root, "Windows");
    let sys32 = s.dir(win, "System32");
    let winsxs = s.dir(win, "WinSxS");
    let mut sys_files = Vec::new();
    for i in 0..6000 {
        let sz = s.r.range(8 * 1024, 3 * MB);
        let ext = s.r.pick(&["dll", "exe", "sys", "mui", "dat"]);
        let f = s.file(sys32, &format!("system_{i}.{ext}"), sz, 120);
        sys_files.push((f, sz, ext));
    }
    for (i, (f, sz, ext)) in sys_files.iter().enumerate() {
        if i % 3 != 0 {
            let comp = s.dir(winsxs, &format!("amd64_microsoft-windows-component{i}_31bf3856ad364e35_10.0.26100.{}_none", 1000 + i % 300));
            let l = s.file(comp, &format!("system_{i}.{ext}"), *sz, 120);
            s.link(*f, l);
        }
    }
    let winsxs_ex = s.dir(winsxs, "Backup");
    s.many(winsxs_ex, 800, &["dll", "cat", "manifest"], 100 * 1024, 9 * MB, (200, 400));
    let inst = s.dir(win, "Installer");
    s.many(inst, 300, &["msi", "msp"], MB, 60 * MB, (30, 900));
    let sd = s.path(win, "SoftwareDistribution\\Download");
    for i in 0..12 {
        let hx = s.r.next() as u128 * (i + 1);
        let d = s.dir(sd, &format!("{hx:032x}"));
        s.many(d, 8, &["cab", "psf", "msu"], 10 * MB, 160 * MB, (15, 60));
    }
    // one installed cumulative update with the checkpoint it builds on, one waiting for a restart
    for (hash, kbs, versions, mb, age) in [
        ("42b16667ca4781c7", &["KB5065426", "KB5043080"][..], &["26100.6584.1.12", "26100.1742.1.10"][..], 2900, 3),
        ("c54b01c4ed09cbab", &["KB5065789"], &["26100.6725.1.9"], 610, 0),
    ] {
        let d = s.dir(sd, hash);
        for kb in kbs {
            s.fl(d, &format!("Windows11.0-{kb}-x64.mumx.esd"), mb / kbs.len() as u64 * MB, age, 0);
        }
        for v in versions {
            let x = s.path(d, &format!("Package_for_RollupFix~~amd64~~{v}\\$dpx$.tmp"));
            s.fl(x, "job.xml", 40 * MB, age, 0);
        }
    }
    let wtemp = s.dir(win, "Temp");
    s.many(wtemp, 200, &["tmp", "log", "etl"], 10 * 1024, 30 * MB, (0, 200));
    let lkr = s.dir(win, "LiveKernelReports");
    s.file(lkr, "WATCHDOG-20250811-1022.dmp", 1100 * MB, 61);
    s.file(lkr, "NDIS-20250402-0931.dmp", 780 * MB, 192);
    let fr = s.path(win, "System32\\DriverStore\\FileRepository");
    for (i, age) in [3u32, 50, 140, 260].iter().enumerate() {
        let d = s.dir(fr, &format!("nv_dispi.inf_amd64_{:016x}", 0x5f3a7_u64 * (i as u64 + 3)));
        s.many(d, 60, &["dll", "bin", "sys"], 2 * MB, 40 * MB, (*age, *age));
    }
    for i in 0..900 {
        let d = s.dir(fr, &format!("driver{i}.inf_amd64_{:016x}", i * 31337));
        s.many(d, 3, &["sys", "inf", "cat"], 8 * 1024, 400 * 1024, (200, 900));
    }
    s.pkgtree(sys32, 6 * GB, 40, &["dll", "exe", "mui"], (60, 200), 2);
    let assembly = s.dir(win, "assembly");
    s.pkgtree(assembly, 3 * GB, 30, &["dll", "ni.dll"], (100, 500), 1);
    // Program files
    let pf = s.dir(root, "Program Files");
    for (app, gb) in [
        ("NVIDIA Corporation", 2.6),
        ("Docker", 3.2),
        ("Microsoft Visual Studio", 14.0),
        ("JetBrains", 6.5),
        ("Blender Foundation", 1.4),
        ("NVIDIA GPU Computing Toolkit", 9.2),
        ("Git", 0.4),
        ("PowerShell", 0.3),
        ("WindowsApps", 11.0),
        ("Microsoft Office", 3.4),
    ] {
        let d = s.dir(pf, app);
        s.pkgtree(d, (gb * GB as f64) as u64, 50, &["dll", "exe", "pak", "dat", "json"], (20, 400), 2);
    }
    let pf86 = s.dir(root, "Program Files (x86)");
    let steam = s.path(pf86, "Steam\\steamapps");
    let common = s.dir(steam, "common");
    for (game, gb, age) in [("Cyberpunk 2077", 72.0, 40u32), ("Baldurs Gate 3", 128.0, 220), ("Hades II", 11.0, 5), ("Factorio", 3.1, 90)] {
        let d = s.dir(common, game);
        s.pkgtree(d, (gb * GB as f64) as u64, 30, &["pak", "bin", "dll", "exe"], (age, age + 30), 2);
    }
    let shc = s.dir(steam, "shadercache");
    s.pkgtree(shc, 2 * GB + 400 * MB, 40, &["bin", "foz"], (1, 60), 1);
    // ProgramData
    let pd = s.dir(root, "ProgramData");
    let pc = s.dir(pd, "Package Cache");
    s.pkgtree(pc, 6 * GB, 10, &["msi", "cab", "exe"], (60, 700), 1);
    let nvdl = s.path(pd, "NVIDIA Corporation\\Downloader");
    s.many(nvdl, 4, &["exe"], 700 * MB, 900 * MB, (10, 100));
    let wer = s.path(pd, "Microsoft\\Windows\\WER\\ReportArchive");
    s.many(wer, 60, &["wer", "hdmp"], 100 * 1024, 30 * MB, (5, 300));
    let nvroot = s.dir(root, "NVIDIA");
    s.pkgtree(nvroot, 1400 * MB, 40, &["dll", "exe", "inf"], (300, 320), 1);

    // ---------------- User profile ----------------
    let home = s.path(root, "Users\\sam");
    let local = s.path(home, "AppData\\Local");
    let roaming = s.path(home, "AppData\\Roaming");
    // Hugging Face
    let hub = s.path(home, ".cache\\huggingface\\hub");
    let hf = [
        ("models--Qwen--Qwen3-8B", 16.4f64, 12u32),
        ("models--meta-llama--Llama-3.1-8B-Instruct", 16.1, 210),
        ("models--black-forest-labs--FLUX.1-dev", 33.7, 160),
        ("models--openai--whisper-large-v3", 3.1, 35),
        ("models--sentence-transformers--all-MiniLM-L6-v2", 0.09, 3),
        ("models--Qwen--Qwen2.5-VL-7B-Instruct", 15.8, 300),
        ("models--stabilityai--stable-diffusion-xl-base-1.0", 13.9, 420),
        ("datasets--HuggingFaceFW--fineweb-edu", 8.2, 150),
    ];
    let mut qwen_files = Vec::new();
    for (name, gb, age) in hf {
        let m = s.dir(hub, name);
        let snap = s.path(m, "snapshots\\a1b2c3d4e5f6");
        let shards = ((gb / 4.0).ceil() as u32).max(1);
        for k in 0..shards {
            let f = s.file(snap, &format!("model-{:05}-of-{:05}.safetensors", k + 1, shards), (gb * GB as f64 / shards as f64) as u64, age);
            if name.contains("Qwen3-8B") {
                qwen_files.push(f);
            }
        }
        s.file(snap, "config.json", 1800, age);
        s.file(snap, "tokenizer.json", 7 * MB, age);
    }
    let torch_hub = s.path(home, ".cache\\torch\\hub\\checkpoints");
    s.many(torch_hub, 6, &["pth"], 90 * MB, 600 * MB, (100, 400));
    // Ollama
    let om = s.path(home, ".ollama\\models");
    let blobs = s.dir(om, "blobs");
    for (i, gbs) in [4.7f64, 9.0, 0.27, 19.0, 2.0].iter().enumerate() {
        s.file(blobs, &format!("sha256-{:064x}", (i as u128 + 7) * 0x9e3779b97f4a7c15), (gbs * GB as f64) as u64, 30 + i as u32 * 40);
    }
    let man = s.path(om, "manifests\\registry.ollama.ai\\library");
    for (m, tag) in [("llama3.1", "8b"), ("qwen2.5-coder", "14b"), ("nomic-embed-text", "latest"), ("deepseek-r1", "32b"), ("gemma3", "4b")] {
        let d = s.dir(man, m);
        s.file(d, tag, 900, 40);
    }
    // LM Studio
    let lms = s.path(home, ".lmstudio\\models\\lmstudio-community");
    for (repo, gb, age) in [("Qwen3-30B-A3B-GGUF", 18.6, 60u32), ("gemma-3-27b-it-GGUF", 16.5, 190), ("Mistral-Small-3.2-24B-Instruct-2506-GGUF", 14.3, 95)] {
        let d = s.dir(lms, repo);
        s.file(d, &format!("{repo}-Q4_K_M.gguf"), (gb * GB as f64) as u64, age);
    }
    // Rust
    let cargo = s.path(home, ".cargo\\registry");
    let cc = s.path(cargo, "cache\\index.crates.io-1949cf8c6b5b557f");
    s.many(cc, 900, &["crate"], 20 * 1024, 3 * MB, (5, 500));
    let csrc = s.path(cargo, "src\\index.crates.io-1949cf8c6b5b557f");
    s.pkgtree(csrc, 3 * GB + 400 * MB, 60, &["rs", "toml", "md"], (5, 500), 2);
    let tcs = s.path(home, ".rustup\\toolchains");
    for (tc, age) in [
        ("stable-x86_64-pc-windows-msvc", 20u32),
        ("nightly-2025-03-01-x86_64-pc-windows-msvc", 220),
        ("nightly-2025-08-14-x86_64-pc-windows-msvc", 60),
        ("1.79.0-x86_64-pc-windows-msvc", 420),
    ] {
        let d = s.dir(tcs, tc);
        s.pkgtree(d, 1300 * MB, 40, &["dll", "rlib", "exe", "html"], (age, age), 1);
    }
    // JVM
    let gc = s.path(home, ".gradle\\caches");
    s.pkgtree(gc, 4800 * MB, 40, &["jar", "bin", "lock"], (3, 300), 2);
    let gw = s.path(home, ".gradle\\wrapper\\dists");
    for v in ["gradle-8.2-bin", "gradle-8.7-bin", "gradle-8.10.2-all"] {
        let d = s.dir(gw, v);
        s.pkgtree(d, 380 * MB, 30, &["jar"], (100, 400), 1);
    }
    let m2 = s.path(home, ".m2\\repository");
    s.pkgtree(m2, 1900 * MB, 30, &["jar", "pom", "sha1"], (60, 600), 2);
    let jcpp = s.path(home, ".javacpp\\cache");
    s.many(jcpp, 30, &["jar", "dll"], 5 * MB, 120 * MB, (100, 300));
    // pnpm store (hard-linked into projects below)
    let store = s.path(home, ".pnpm-store\\v10\\files");
    let mut store_files: Vec<(u32, u64)> = Vec::new();
    for b in 0..64 {
        let d = s.dir(store, &format!("{b:02x}"));
        for k in 0..220 {
            let sz = s.r.range(500, 400 * 1024);
            let ag = s.r.range(5, 300) as u32;
            let f = s.file(d, &format!("{:062x}", (b as u128 * 1000 + k as u128) * 0x2545F4914F6CDD1D), sz, ag);
            store_files.push((f, sz));
        }
    }
    let npmc = s.path(home, "npm-cache\\_cacache");
    s.pkgtree(npmc, 2300 * MB, 80, &["", "json"], (2, 400), 2);
    let bun = s.path(home, ".bun\\install\\cache");
    s.pkgtree(bun, 900 * MB, 60, &["js", "json", "tgz"], (10, 200), 1);
    // Android / VMs
    let avd = s.path(home, ".android\\avd");
    for (n, gb, age) in [("Pixel_7_API_34.avd", 9.2, 140u32), ("Medium_Phone_API_35.avd", 7.1, 12)] {
        let d = s.dir(avd, n);
        s.file(d, "userdata-qemu.img.qcow2", (gb * 0.7 * GB as f64) as u64, age);
        s.file(d, "cache.img", (gb * 0.3 * GB as f64) as u64, age);
    }
    let vb = s.path(home, "VirtualBox VMs");
    for (n, gb, age) in [("Ubuntu 22.04 Server", 24.0, 480u32), ("Win10-Testbed", 41.0, 610)] {
        let d = s.dir(vb, n);
        s.file(d, &format!("{n}.vdi"), (gb * GB as f64) as u64, age);
        s.file(d, &format!("{n}.vbox"), 9000, age);
    }
    // ML misc caches
    for (p, sz, age) in [
        (".triton\\cache", 650 * MB, 4u32),
        (".cvlface_cache", 1200 * MB, 200),
        (".fiftyone", 3100 * MB, 90),
        (".skiko", 210 * MB, 30),
        (".dspy_cache", 350 * MB, 40),
        ("cachedir_joblib", 2200 * MB, 100),
        (".modelscope", 5 * GB, 260),
        (".unsloth", 480 * MB, 20),
    ] {
        let d = s.path(home, p);
        s.pkgtree(d, sz, 20, &["bin", "json", "pkl", "db"], (age, age + 10), 1);
    }
    // Projects with node_modules (pnpm-linked), Rust targets, venvs
    let uvc = s.path(local, "uv\\cache\\archive-v0");
    let mut uv_torch: Vec<(u32, u64, String)> = Vec::new();
    for (i, (n, sz)) in
        [("torch_cuda.dll", 1300 * MB), ("cudnn_engines_precompiled64_9.dll", 610 * MB), ("cublasLt64_12.dll", 540 * MB), ("torch_cpu.dll", 420 * MB), ("nccl.dll", 230 * MB)]
            .iter()
            .enumerate()
    {
        let d = s.path(uvc, &format!("Zx{i}aQ9\\torch\\lib"));
        let f = s.file(d, n, *sz, 50);
        uv_torch.push((f, *sz, n.to_string()));
    }
    let uvsimple = s.path(local, "uv\\cache\\simple-v16");
    s.many(uvsimple, 300, &["msgpack"], 2 * 1024, 300 * 1024, (1, 100));
    let uvwheels = s.path(local, "uv\\cache\\wheels-v5");
    s.pkgtree(uvwheels, 5 * GB, 30, &["whl", "msgpack"], (5, 300), 1);
    let gp = s.dir(home, "code");
    let projects = [
        ("orbit-api", "js", 15u32),
        ("vision-lab", "py", 40),
        ("storefront", "js", 220),
        ("pose-coach", "py", 70),
        ("fare-watch", "js", 8),
        ("trace2sdk", "rs", 30),
        ("tiny-orm", "rs", 400),
        ("pdf-pipeline", "py", 120),
        ("voice-agent", "py", 260),
        ("retro-ui", "js", 3),
        ("spider-rs", "rs", 180),
        ("wakeword-satellite", "py", 25),
        ("personal-agent", "rs", 6),
        ("photogrammetry-rack", "py", 330),
        ("riftbound", "js", 500),
    ];
    for (pi, (name, kind, age)) in projects.iter().enumerate() {
        let p = s.dir(gp, name);
        let src = s.dir(p, "src");
        let n_src = 40 + (pi * 7) % 60;
        s.many(
            src,
            n_src,
            &[match *kind {
                "js" => "tsx",
                "py" => "py",
                _ => "rs",
            }],
            500,
            30_000,
            (*age, *age + 20),
        );
        let g = s.dir(p, ".git");
        let gsz = s.r.range(20 * MB, 900 * MB);
        s.pkgtree(g, gsz, 50, &["pack", "idx", ""], (*age, *age + 5), 1);
        match *kind {
            "js" => {
                s.file(p, "package.json", 2400, *age);
                s.file(p, "pnpm-lock.yaml", 300_000, *age);
                let nm = s.dir(p, "node_modules");
                let pn = s.path(nm, ".pnpm");
                // hard links into the store
                let take = 600 + (pi * 131) % 900;
                for k in 0..take {
                    let (sf, sz) = store_files[(k * 7 + pi * 13) % store_files.len()];
                    let d = s.path(pn, &format!("pkg{}@1.{}.0\\node_modules\\pkg{}", k / 12, k % 7, k / 12));
                    let f = s.file(d, &format!("file{k}.js"), sz, *age);
                    s.link(sf, f);
                }
                // some unlinked files (built native modules)
                let native = s.path(nm, ".pnpm\\esbuild-windows-64@0.21.5\\node_modules\\esbuild-windows-64");
                s.file(native, "esbuild.exe", 9 * MB, *age);
                if pi % 2 == 0 {
                    let nx = s.dir(p, ".next");
                    let nsz = s.r.range(200 * MB, 1200 * MB);
                    s.pkgtree(nx, nsz, 40, &["js", "map", "pack"], (*age, *age + 1), 1);
                }
                if *name == "orbit-api" {
                    let ab = s.path(p, "android\\app\\build");
                    let android = s.path(p, "android");
                    s.file(android, "build.gradle", 4000, *age);
                    s.pkgtree(ab, 2600 * MB, 40, &["dex", "so", "apk", "class"], (*age, *age + 2), 2);
                }
            }
            "py" => {
                s.file(p, "pyproject.toml", 1500, *age);
                s.file(p, "uv.lock", 400_000, *age);
                let venv = s.dir(p, ".venv");
                s.file(venv, "pyvenv.cfg", 300, *age);
                let lib = s.path(venv, "Lib\\site-packages\\torch\\lib");
                for (f, sz, n) in uv_torch.clone() {
                    let l = s.file(lib, &n, sz, *age);
                    s.link(f, l);
                }
                let sp = s.path(venv, "Lib\\site-packages");
                let ssz = s.r.range(300 * MB, 1500 * MB);
                s.pkgtree(sp, ssz, 50, &["py", "pyd", "pyc"], (*age, *age + 1), 2);
                let pc = s.dir(src, "__pycache__");
                s.many(pc, 30, &["pyc"], 2000, 60_000, (*age, *age));
                if pi % 3 == 0 {
                    let wb = s.dir(p, "wandb");
                    for r in 0..6 {
                        let rd = s.dir(wb, &format!("run-20250{}{:02}_120000-{:08x}", 1 + r % 9, 10 + r, r * 7777));
                        s.many(rd, 20, &["wandb", "json", "log"], 10_000, 20 * MB, (*age + r as u32 * 3, *age + 30));
                    }
                    s.file(wb, "latest-run", 0, *age);
                }
            }
            _ => {
                s.file(p, "Cargo.toml", 1200, *age);
                s.file(p, "Cargo.lock", 90_000, *age);
                let t = s.dir(p, "target");
                s.file(t, "CACHEDIR.TAG", 177, *age);
                let dbg = s.path(t, "debug\\deps");
                let tsize = s.r.range(2 * GB, 12 * GB);
                s.pkgtree(dbg, tsize, 60, &["rlib", "rmeta", "pdb", "exe", "dll"], (*age, *age + 1), 2);
                let inc = s.path(t, "debug\\incremental");
                let isz = s.r.range(300 * MB, 2 * GB);
                s.pkgtree(inc, isz, 40, &["bin", "o"], (*age, *age + 1), 1);
            }
        }
    }
    // Visual Studio solution
    let vs = s.path(home, "source\\repos\\EngineTools");
    s.file(vs, "EngineTools.sln", 8000, 150);
    let dotv = s.dir(vs, ".vs");
    s.file(dotv, "Browse.VC.db", 1800 * MB, 150);
    let ipch = s.path(dotv, "EngineTools\\v17\\ipch");
    s.many(ipch, 20, &["ipch"], 30 * MB, 120 * MB, (150, 150));
    let proj = s.dir(vs, "Core");
    s.file(proj, "Core.csproj", 4000, 150);
    let bin = s.path(proj, "bin\\Debug\\net8.0");
    s.many(bin, 120, &["dll", "pdb", "exe"], 50_000, 8 * MB, (150, 150));
    let obj = s.dir(proj, "obj");
    s.many(obj, 80, &["cache", "dll", "json"], 1000, 3 * MB, (150, 150));
    // scratch folders
    for (n, gb, age) in [("scratch-a", 4.2, 300u32), ("scratch-b", 1.2, 90), ("scratch-c", 0.6, 60), ("scratch-d", 2.8, 30), ("scratch-e", 0.3, 9)] {
        let d = s.dir(home, n);
        s.pkgtree(d, (gb * GB as f64) as u64, 20, &["zip", "json", "png", "mp4", "csv"], (age, age + 5), 1);
    }
    // Downloads
    let dl = s.dir(home, "Downloads");
    for (n, gb, age) in [
        ("ubuntu-24.04.2-desktop-amd64.iso", 6.1, 200u32),
        ("Win11_24H2_EnglishInternational_x64.iso", 5.6, 330),
        ("CUDA_12.6.2_windows.exe", 3.2, 260),
        ("cudnn-windows-x86_64-9.5.0.50_cuda12-archive.zip", 0.9, 250),
        ("DockerDesktopInstaller.exe", 0.6, 120),
        ("Blender-4.2.0-windows-x64.msi", 0.38, 150),
        ("VSCodeUserSetup-x64-1.104.0.exe", 0.1, 20),
        ("dataset-coco-2017-val.zip", 0.8, 400),
        ("StarTrek_Voyager_EF2_Patch.zip", 1.1, 600),
        ("node-v22.11.0-x64.msi", 0.03, 90),
    ] {
        s.file(dl, n, (gb * GB as f64) as u64, age);
    }
    let coco = s.dir(dl, "dataset-coco-2017-val");
    s.many(coco, 500, &["jpg"], 100_000, 300_000, (400, 400));
    s.many(dl, 120, &["pdf", "png", "docx", "json"], 20_000, 8 * MB, (1, 700));
    // Media (cold)
    let vids = s.dir(home, "Videos");
    let caps = s.dir(vids, "Captures");
    s.many(caps, 60, &["mp4"], 200 * MB, 2 * GB, (20, 300));
    let old = s.dir(vids, "Iceland 2022");
    s.many(old, 80, &["mp4", "mov"], 300 * MB, 1500 * MB, (1100, 1150));
    let pics = s.dir(home, "Pictures");
    let pexp = s.dir(pics, "Lisbon 2024");
    s.many(pexp, 1200, &["jpg", "heic", "dng"], 2 * MB, 40 * MB, (500, 520));
    let docs = s.dir(home, "Documents");
    s.many(docs, 400, &["pdf", "docx", "xlsx", "md"], 10_000, 20 * MB, (5, 1500));
    // marked offline (attrib +O) but its data is still here
    s.fl(docs, "Tax return 2019.zip", 48 * MB, 1900, flags::OFFLINE);
    // OneDrive with cloud placeholders
    let od = s.dir(home, "OneDrive");
    let odd = s.dir(od, "Archive");
    for i in 0..300 {
        let sz = s.r.range(MB, 200 * MB);
        s.fl(odd, &format!("scan_{i:04}.pdf"), sz, 800, flags::CLOUD | flags::OFFLINE);
    }
    let odl = s.dir(od, "Work");
    s.many(odl, 150, &["pptx", "xlsx", "pdf"], MB, 80 * MB, (30, 600));
    // AppData\Local
    let temp = s.dir(local, "Temp");
    s.many(temp, 900, &["tmp", "log", "zip", "msi", "cab"], 1000, 40 * MB, (0, 400));
    let ti = s.dir(temp, "torchinductor_sam");
    s.pkgtree(ti, 1500 * MB, 40, &["py", "so", "cubin", "json"], (5, 80), 2);
    let gr = s.dir(temp, "gradio");
    s.many(gr, 200, &["png", "wav", "mp4"], 100_000, 20 * MB, (10, 200));
    // WSL's crash dumps of Linux programs (older than a week: Temp's age sweep holds them too)
    let wc = s.dir(temp, "wsl-crashes");
    for (name, mb, age) in [
        ("wsl-crash-1759322400-4127-_usr_share_code_code-11.dmp", 2300u64, 9u32),
        ("wsl-crash-1758112800-2981-_usr_bin_rg-6.dmp", 1650, 23),
        ("wsl-crash-1756557600-198-_usr_bin_weston-11.dmp", 640, 41),
    ] {
        s.fl(wc, name, mb * MB, age, 0);
    }
    // a trace of WSLg's Remote Desktop client per WSL start
    let rd = s.path(temp, "DiagOutputDir\\RdClientAutoTrace");
    for i in 0..140u32 {
        let (day, start) = (i / 20, i % 20);
        s.fl(rd, &format!("RdClientAutoTrace-WppAutoTrace-202510{:02}-{:02}1249-{:03}.etl", 10 - day, 22 - start, 100 + i), 10 * MB, 1 + day, 0);
    }
    let uwer = s.path(local, "Microsoft\\Windows\\WER\\ReportArchive\\AppCrash_blender.exe_6f2c41d8e0a7b3c5");
    s.fl(uwer, "memory.hdmp", 310 * MB, 64, 0);
    s.fl(uwer, "Report.wer", 24 * 1024, 64, 0);
    let pip = s.path(local, "pip\\cache\\http-v2");
    s.pkgtree(pip, 3 * GB, 50, &["", "body"], (5, 500), 2);
    let docker_disk = s.path(local, "Docker\\wsl\\disk");
    s.file(docker_disk, "docker_data.vhdx", 64 * GB + 300 * MB, 1);
    let lsd = s.path(local, "Packages\\CanonicalGroupLimited.Ubuntu24.04LTS_79rhkp1fndgsc\\LocalState");
    let ubuntu_vhdx = s.file(lsd, "ext4.vhdx", 141 * GB + 512 * MB, 0);
    let orphan = s.path(local, "wsl\\{8a3c7d21-55fe-4c9a-9b16-0d3f3c2b9e11}");
    s.file(orphan, "ext4.vhdx", 12 * GB + 700 * MB, 410);
    let nvx = s.path(local, "NVIDIA\\DXCache");
    s.many(nvx, 300, &["nvph", "toc"], 100_000, 10 * MB, (1, 200));
    let d3d = s.dir(local, "D3DSCache");
    s.pkgtree(d3d, 420 * MB, 30, &["idx", "val", "lock"], (1, 90), 1);
    for prof in ["Default", "Profile 1"] {
        let ch = s.path(local, &format!("Google\\Chrome\\User Data\\{prof}"));
        let c = s.path(ch, "Cache\\Cache_Data");
        s.many(c, 400, &[""], 4000, 2 * MB, (0, 30));
        let cc = s.dir(ch, "Code Cache");
        s.pkgtree(cc, 600 * MB, 40, &[""], (0, 30), 1);
        let sw = s.path(ch, "Service Worker\\CacheStorage");
        s.pkgtree(sw, 900 * MB, 40, &[""], (0, 60), 1);
    }
    let edge = s.path(local, "Microsoft\\Edge\\User Data\\Default\\Cache\\Cache_Data");
    s.many(edge, 200, &[""], 4000, 2 * MB, (0, 40));
    let jb = s.dir(local, "JetBrains");
    for (v, gb, age) in [("PyCharm2024.3", 2.1, 300u32), ("PyCharm2025.2", 3.0, 2), ("IntelliJIdea2025.1", 1.4, 120), ("RustRover2025.2", 2.2, 4), ("RustRover2024.3", 1.9, 330)] {
        let d = s.dir(jb, v);
        s.pkgtree(d, (gb * GB as f64) as u64, 30, &["dat", "len", "keys"], (age, age + 2), 1);
    }
    let gob = s.dir(local, "go-build");
    s.pkgtree(gob, 1600 * MB, 60, &["", "d"], (5, 200), 1);
    let pw = s.dir(local, "ms-playwright");
    for b in ["chromium-1140", "chromium-1161", "firefox-1466", "webkit-2104"] {
        let d = s.dir(pw, b);
        s.pkgtree(d, 480 * MB, 30, &["dll", "exe", "pak"], (60, 300), 1);
    }
    let yc = s.path(local, "Yarn\\Cache\\v6");
    s.many(yc, 500, &["tgz"], 10_000, 3 * MB, (100, 600));
    let cd = s.dir(local, "CrashDumps");
    s.many(cd, 12, &["dmp"], 20 * MB, 120 * MB, (3, 200));
    // Roaming: editors and electron apps
    for (app, scale) in [("Code", 1.0), ("Code - Insiders", 0.6), ("Cursor", 0.8), ("discord", 0.5), ("Slack", 0.4), ("Notion", 0.3), ("Antigravity", 0.5)] {
        let a = s.dir(roaming, app);
        for (sub, mb) in [("Cache", 420.0), ("CachedData", 1100.0), ("Code Cache", 300.0), ("GPUCache", 40.0), ("logs", 260.0)] {
            let d = s.dir(a, sub);
            s.pkgtree(d, (mb * scale * MB as f64) as u64, 30, &["", "js", "log"], (0, 120), 1);
        }
        if app.starts_with("Code") || app == "Cursor" || app == "Antigravity" {
            let ws = s.path(a, "User\\workspaceStorage");
            s.pkgtree(ws, (2400.0 * scale * MB as f64) as u64, 20, &["vscdb", "json"], (0, 400), 1);
            let vsix = s.dir(a, "CachedExtensionVSIXs");
            s.many(vsix, 40, &[""], 2 * MB, 60 * MB, (2, 200));
        }
    }
    // duplicates (fixed sizes and dates, no random draws, so nothing above moves): a
    // second ISO (a third is in WSL), a thesis backed up whole and one recording of it,
    // also shared from OneDrive (kept on this device: synced, the copy cleaning keeps)
    let isos = s.path(home, "Documents\\ISOs");
    s.fl(isos, "ubuntu-24.04.2-desktop-amd64.iso", (6.1 * GB as f64) as u64, 420, 0);
    let th = s.path(home, "Documents\\Thesis 2023");
    thesis(&mut s, th);
    let th = s.path(home, "Documents\\Backup\\Thesis 2023");
    thesis(&mut s, th);
    s.fl(dl, "interview-01.wav", 182 * MB, 650, 0);
    let odr = s.dir(od, "Recordings");
    s.fl(odr, "interview-01.wav", 182 * MB, 400, flags::REPARSE | flags::SYNCED);
    let t = s.b.finalize(TreeInfo {
        label: "C:".into(),
        root_path: "C:\\".into(),
        fs: "NTFS".into(),
        method: ScanMethod::Mft,
        total_bytes: 1863 * GB,
        free_bytes: 0,
        scanned_at: 0,
        ..Default::default()
    });
    let _ = qwen_files;
    let _ = ubuntu_vhdx;
    let vhdx = t.resolve("Users\\sam\\AppData\\Local\\Packages\\CanonicalGroupLimited.Ubuntu24.04LTS_79rhkp1fndgsc\\LocalState\\ext4.vhdx").expect("demo vhdx");
    (t, vhdx, 0)
}

/// A thesis folder with fixed contents (two copies make a duplicate folder).
fn thesis(s: &mut B, d: u32) {
    let iv = s.dir(d, "interviews");
    for (i, mb) in [182u64, 164, 201].into_iter().enumerate() {
        s.fl(iv, &format!("interview-0{}.wav", i + 1), mb * MB, 650, 0);
    }
    s.fl(d, "survey-data.parquet", 48 * MB, 650, 0);
    s.fl(d, "thesis.docx", 4 * MB, 650, 0);
    s.fl(d, "thesis.pdf", 7 * MB, 650, 0);
    let fig = s.dir(d, "figures");
    for i in 0..24u64 {
        s.fl(fig, &format!("fig{i:02}.png"), 150_000 + i * 9_000, 650, 0);
    }
}

fn linux_tree(seed: u64) -> (TreeBuilder, HelperInfo) {
    let mut s = B { b: TreeBuilder::new(false), r: Rng(seed.wrapping_mul(7) | 1), linux: true, next_key: 1 << 50, dirs: Default::default(), links: Default::default() };
    let root = s.b.push(NONE, "/", flags::DIR | flags::FS_ROOT, 0, 4096, NOW);
    s.b.root = root;
    let usr = s.dir(root, "usr");
    s.pkgtree(usr, 5 * GB + 300 * MB, 60, &["so", "py", "h", "", "gz"], (30, 500), 3);
    let docker = s.path(root, "var/lib/docker/overlay2");
    for i in 0..18 {
        let d = s.dir(docker, &format!("{:064x}", (i as u128 + 3) * 0x9e3779b97f4a7c15));
        let sz = s.r.range(300 * MB, 2 * GB);
        s.pkgtree(d, sz, 40, &["so", "py", "", "js"], (10, 400), 2);
    }
    let apt = s.path(root, "var/cache/apt/archives");
    s.many(apt, 300, &["deb"], 100_000, 40 * MB, (5, 300));
    let journal = s.path(root, "var/log/journal/3f1e2d4c5b6a79881726354a4b3c2d1e");
    s.many(journal, 40, &["journal"], 40 * MB, 128 * MB, (1, 200));
    let tmp = s.dir(root, "tmp");
    s.many(tmp, 200, &["log", "tmp", "sock"], 1000, 10 * MB, (0, 90));
    let snaps = s.path(root, "var/lib/snapd/snaps");
    for (n, sz) in [("core22_1380.snap", 77 * MB), ("core22_1564.snap", 77 * MB), ("lxd_29351.snap", 95 * MB), ("lxd_30131.snap", 96 * MB), ("snapd_21759.snap", 39 * MB)] {
        s.file(snaps, n, sz, 100);
    }
    let home = s.path(root, "home/sam");
    let cache = s.dir(home, ".cache");
    let pip = s.dir(cache, "pip");
    s.pkgtree(pip, 2400 * MB, 50, &["", "body"], (3, 300), 2);
    let uv = s.dir(cache, "uv");
    s.pkgtree(uv, 6 * GB, 50, &["whl", "so", "py"], (1, 300), 2);
    let hub = s.path(cache, "huggingface/hub");
    let m = s.path(hub, "models--Qwen--Qwen3-8B/snapshots/a1b2c3d4e5f6");
    for k in 0..5 {
        s.file(m, &format!("model-{:05}-of-00005.safetensors", k + 1), (16.4 * GB as f64 / 5.0) as u64, 14);
    }
    let m2 = s.path(hub, "models--BAAI--bge-m3/snapshots/f0e1d2");
    s.file(m2, "model.safetensors", 2270 * MB, 80);
    let npm = s.path(home, ".npm/_cacache");
    s.pkgtree(npm, 1800 * MB, 60, &["", "json"], (2, 300), 2);
    let pnpm = s.path(home, ".local/share/pnpm/store/v10/files");
    s.pkgtree(pnpm, 3 * GB, 80, &["", "json"], (5, 300), 2);
    let vss = s.path(home, ".vscode-server/bin");
    for (i, age) in [2u32, 30, 61, 95, 130, 170].iter().enumerate() {
        let d = s.dir(vss, &format!("{:040x}", (i as u128 + 11) * 0x517c_c1b7_2722_0a95_u128));
        s.pkgtree(d, 240 * MB, 40, &["js", "node", "json"], (*age, *age), 1);
    }
    let cs = s.path(home, ".cursor-server/bin");
    for (i, age) in [5u32, 44, 88].iter().enumerate() {
        let d = s.dir(cs, &format!("{:040x}", (i as u128 + 5) * 0x3c6e_f372_fe94_f82b));
        s.pkgtree(d, 300 * MB, 40, &["js", "node"], (*age, *age), 1);
    }
    let tcs = s.path(home, ".rustup/toolchains");
    for (tc, age) in [("stable-x86_64-unknown-linux-gnu", 15u32), ("nightly-2025-05-20-x86_64-unknown-linux-gnu", 150)] {
        let d = s.dir(tcs, tc);
        s.pkgtree(d, 1200 * MB, 40, &["so", "rlib", "html"], (age, age), 1);
    }
    let cr = s.path(home, ".cargo/registry/src/index.crates.io-1949cf8c6b5b557f");
    s.pkgtree(cr, 2 * GB, 60, &["rs", "toml"], (5, 300), 2);
    let conda = s.path(home, "miniconda3/pkgs");
    s.pkgtree(conda, 4 * GB, 40, &["conda", "json", "so"], (60, 400), 2);
    let projs = s.dir(home, "projects");
    for (i, (n, k, age)) in [
        ("wakeword-trainer", "py", 20u32),
        ("faceless-reid", "py", 45),
        ("yoga-flow-finder", "js", 10),
        ("mcp-flights", "js", 140),
        ("zil-compiler", "rs", 300),
        ("sdr-station", "py", 60),
    ]
    .iter()
    .enumerate()
    {
        let p = s.dir(projs, n);
        let src = s.dir(p, "src");
        s.many(
            src,
            50,
            &[match *k {
                "js" => "ts",
                "py" => "py",
                _ => "rs",
            }],
            500,
            30_000,
            (*age, *age + 10),
        );
        match *k {
            "js" => {
                s.file(p, "package.json", 2000, *age);
                let nm = s.dir(p, "node_modules");
                let sz = s.r.range(300 * MB, 1200 * MB);
                s.pkgtree(nm, sz, 80, &["js", "json", "map", "ts"], (*age, *age + 1), 3);
            }
            "py" => {
                s.file(p, "pyproject.toml", 1500, *age);
                let v = s.dir(p, ".venv");
                s.file(v, "pyvenv.cfg", 300, *age);
                let lib = s.path(v, "lib/python3.12/site-packages");
                let sz = s.r.range(2 * GB, 6 * GB);
                s.pkgtree(lib, sz, 60, &["py", "so", "pyc"], (*age, *age + 1), 3);
                if i % 2 == 0 {
                    let ll = s.dir(p, "lightning_logs");
                    s.many(ll, 30, &["ckpt", "tfevents"], 5 * MB, 400 * MB, (*age, *age + 5));
                }
            }
            _ => {
                s.file(p, "Cargo.toml", 1000, *age);
                let t = s.dir(p, "target");
                s.file(t, "CACHEDIR.TAG", 177, *age);
                let sz = s.r.range(2 * GB, 8 * GB);
                s.pkgtree(t, sz, 60, &["rlib", "rmeta", "o", "d"], (*age, *age + 1), 2);
            }
        }
    }
    let tr = s.path(home, ".local/share/Trash/files");
    s.many(tr, 30, &["zip", "tar", "log"], MB, 300 * MB, (10, 200));
    let rt = s.dir(root, "root");
    s.many(rt, 10, &["log", "sh"], 100, 50_000, (10, 300));
    // the third copy of the ISO in Windows' Downloads and Documents
    let isos = s.path(home, "isos");
    s.fl(isos, "ubuntu-24.04.2-desktop-amd64.iso", (6.1 * GB as f64) as u64, 30, 0);
    let files_alloc: u64 = s.b.nodes.iter().map(|n| n.alloc).sum();
    let used = files_alloc + 1900 * MB;
    let total = 1024 * GB;
    let info = HelperInfo {
        distro: "Ubuntu-24.04".into(),
        os_name: "Ubuntu 24.04.3 LTS".into(),
        kernel: "6.6.87.2-microsoft-standard-WSL2".into(),
        root_path: "/".into(),
        fs_type: "ext4".into(),
        fs_source: "/dev/sdd".into(),
        total_bytes: total,
        free_bytes: total - used,
        avail_bytes: total - used,
        used_bytes: used,
        scan_ms: 2140,
        files: s.b.nodes.len() as u64,
        dirs: 0,
        errors: 0,
        unread: Vec::new(),
        nodes: s.b.nodes.len() as u64,
        mounts: vec![],
        homes: vec!["/home/sam".into(), "/root".into()],
        has_docker: true,
        has_systemd: true,
        fstrim_timer: false,
        helper_version: "demo".into(),
    };
    (s.b, info)
}

/// Completes the drive as a real scan does (see `sizecheck::finish_volume`):
/// used space no file accounts for, most of it reserved, and free space.
fn finish_drive(t: &mut Tree) {
    let counted = t.used();
    t.add_virtual_child(t.root, "Unaccounted space", flags::UNACCOUNTED, 0, 9 * GB);
    t.info.free_bytes = t.info.total_bytes.saturating_sub(t.used());
    t.add_virtual_child(t.root, "Free space", flags::FREE, 0, t.info.free_bytes);
    let space = Some(Space { total: t.info.total_bytes, free: t.info.free_bytes });
    t.info.check = Some(SizeCheck {
        before: space,
        after: space,
        counted,
        orphans: Some(Orphans { files: 0, bytes: 0 }),
        shadow_copies: sizecheck::shadow_copies(t),
        reserved: Some(7 * GB),
        elevated: true,
    });
}

/// Builds the demo C: drive with a grafted Ubuntu disk, and a matching Env.
pub fn build(seed: u64) -> (Tree, Env) {
    let (mut t, vhdx, _) = win_tree(seed);
    let (lb, info) = linux_tree(seed);
    let vhdx_alloc = t.node(vhdx).alloc;
    let inner = crate::wsl::wrap_for_graft(lb, &info, vhdx_alloc, "Ubuntu-24.04");
    t.graft(vhdx, &inner, "Ubuntu-24.04");
    finish_drive(&mut t);
    let env = Env {
        now: NOW,
        ram_bytes: 64 * GB,
        wsl: vec![
            WslDistro {
                name: "Ubuntu-24.04".into(),
                vhdx: "C:\\Users\\sam\\AppData\\Local\\Packages\\CanonicalGroupLimited.Ubuntu24.04LTS_79rhkp1fndgsc\\LocalState\\ext4.vhdx".into(),
                version: 2,
                running: true,
                default: true,
                sparse: Some(false),
            },
            WslDistro { name: "docker-desktop".into(), vhdx: String::new(), version: 2, running: true, default: false, sparse: None },
        ],
        docker: Some(DockerDf {
            images: 28 * GB,
            images_reclaimable: 11 * GB,
            containers: 300 * MB,
            containers_reclaimable: 200 * MB,
            volumes: 6 * GB,
            volumes_reclaimable: 1536 * MB,
            build_cache: 9 * GB,
            build_cache_reclaimable: 9 * GB,
        }),
        min_bytes: 64 * MB,
        user: Some("sam".into()),
        user_sid: Some("S-1-5-21-3623811015-3361044348-30300820-1001".into()),
        windows: Some(crate::insights::RunningWindows { dir: "C:\\Windows".into(), build: 26100, ubr: 6584 }),
        excluded: vec![],
        large_file: GB,
        wsl_cards: Default::default(),
        games: [
            ("Baldurs Gate 3", "Baldur's Gate 3", 1086940u32, 231u32),
            ("Cyberpunk 2077", "Cyberpunk 2077", 1091500, 46),
            ("Hades II", "Hades II", 1145350, 2),
            ("Factorio", "Factorio", 427520, 97),
        ]
        .iter()
        .map(|(dir, name, appid, days)| crate::insights::Game {
            library: "C:\\Program Files (x86)\\Steam\\steamapps".into(),
            installdir: dir.to_string(),
            appid: *appid,
            name: name.to_string(),
            last_played: (NOW.saturating_sub(days * 1440) as i64) * 60,
        })
        .collect(),
    };
    (t, env)
}

/// The demo as a fresh scan delivers it: the C: drive with the Ubuntu disk
/// not looked inside yet, and that disk's interior as a WSL scan returns it,
/// ready to graft (`build` is the two put together).
pub fn scan_parts(seed: u64) -> (Tree, Tree) {
    let (mut t, vhdx, _) = win_tree(seed);
    let (lb, info) = linux_tree(seed);
    let inner = crate::wsl::wrap_for_graft(lb, &info, t.node(vhdx).alloc, "Ubuntu-24.04");
    finish_drive(&mut t);
    (t, inner)
}

/// The Ubuntu disk's interior as looking inside it again returns it: its
/// unused space is left to the graft, which measures it against the disk file
/// as the tree has it now (a compacted disk has none).
pub fn wsl_interior(seed: u64) -> Tree {
    let (lb, info) = linux_tree(seed);
    crate::wsl::wrap_for_graft(lb, &info, 0, "Ubuntu-24.04")
}

/// The demo machine as a rescan of `paths` finds it now (the shape of a real
/// rescan, see `Tree::splice`: one child of the root per place, named by its
/// path, none for a place that is gone): each place as the tree has it, with
/// what the demo's cleaning commands would have done (see `shows`): Docker's
/// disk compacted, the component store's older superseded backups removed, uv
/// caches pruned, conda's package tarballs removed, WSL disks compacted. Doing
/// it twice changes nothing more.
pub fn rescan(t: &Tree, paths: &[String]) -> Tree {
    let mut b = TreeBuilder::new(!t.info.linux);
    let root = b.push(NONE, "", flags::DIR, 0, 0, 0);
    b.root = root;
    let mut effect = |t: &Tree, id: u32, nd: &mut Node| {
        let name = t.name_bytes(id);
        if t.node(id).flags & flags::CONTAINER != 0 {
            let slack: u64 = t.children(id).iter().map(|&c| t.node(c)).filter(|c| c.flags & (flags::SLACK | flags::DELETED) == flags::SLACK).map(|c| c.alloc).sum();
            nd.alloc = nd.alloc.saturating_sub(slack);
            nd.size = nd.size.saturating_sub(slack);
        } else if !nd.is_dir() && name.eq_ignore_ascii_case(b"docker_data.vhdx") {
            let compacted = 29 * GB + 700 * MB;
            nd.alloc = nd.alloc.min(compacted);
            nd.size = nd.size.min(compacted);
        } else if !nd.is_dir() {
            return outlives_commands(t, id, nd.mtime);
        }
        true
    };
    for p in paths {
        if let Some(n) = t.resolve(p) {
            t.copy_into(n, &mut b, root, p, &mut effect);
        }
    }
    b.finalize(TreeInfo { label: "rescan".into(), linux: t.info.linux, ..Default::default() })
}

/// Docker's figures as `docker system df` gives them once the demo's
/// cleaning commands ran (see `rescan`): nothing reclaimable is left.
pub fn docker_pruned(df: &DockerDf) -> DockerDf {
    DockerDf {
        images: df.images.saturating_sub(df.images_reclaimable),
        images_reclaimable: 0,
        containers: df.containers.saturating_sub(df.containers_reclaimable),
        containers_reclaimable: 0,
        volumes: df.volumes.saturating_sub(df.volumes_reclaimable),
        volumes_reclaimable: 0,
        build_cache: df.build_cache.saturating_sub(df.build_cache_reclaimable),
        build_cache_reclaimable: 0,
    }
}

/// Whether a rescan of the demo shows what command `cmd` would have done (see
/// `rescan`): compacting a disk, DISM's component cleanup, `uv cache prune`
/// and `conda clean`. Others change nothing it shows: a listing frees nothing,
/// and what a prune frees inside Docker's disk leaves the disk file as it is.
pub fn shows(cmd: &str) -> bool {
    let c = cmd.to_ascii_lowercase();
    ["compact vdisk", "fstrim", "/startcomponentcleanup", "uv cache prune", "conda clean"].iter().any(|k| c.contains(k))
}

/// Whether file `id` outlives the demo's cleaning commands: `uv cache prune`
/// takes what uv has not used for two months, `conda clean` the package
/// tarballs, DISM the component store's backups older than ten months.
fn outlives_commands(t: &Tree, id: u32, mtime: u32) -> bool {
    let name = t.name_bytes(id);
    let mut below: &[u8] = b"";
    for a in t.ancestors(id) {
        let nm = t.name_bytes(a);
        let is = |dir: &[u8], sub: &[u8]| nm.eq_ignore_ascii_case(dir) && below.eq_ignore_ascii_case(sub);
        // uv\cache (Windows), .cache/uv (Linux)
        if is(b"uv", b"cache") || (nm == b".cache" && below == b"uv") {
            return mtime >= NOW - 60 * DAY;
        }
        if [&b"miniconda3"[..], b"anaconda3", b"miniforge3", b".conda"].iter().any(|d| is(d, b"pkgs")) {
            return !(name.ends_with(b".conda") || name.ends_with(b".tar.bz2"));
        }
        if is(b"WinSxS", b"Backup") {
            return mtime >= NOW - 300 * DAY;
        }
        below = nm;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tree::{assert_consistent, Spliced};

    /// Rescans `paths` of the demo the way the app does and splices the result in.
    fn rescan_paths(t: &mut Tree, paths: &[&str]) -> Vec<Spliced> {
        let paths: Vec<String> = paths.iter().map(|p| p.to_string()).collect();
        let fresh = rescan(t, &paths);
        let pairs: Vec<(u32, Option<u32>)> = paths.iter().map(|p| (t.resolve(p).unwrap(), fresh.find_child_exact(fresh.root, p))).collect();
        let res = t.splice(&[(&fresh, &pairs)]);
        assert_consistent(t);
        res.into_iter().map(|r| r.expect("spliced")).collect()
    }

    fn slack(t: &Tree, disk: &str) -> u64 {
        let d = t.resolve(disk).unwrap();
        t.children(d).iter().map(|&c| t.node(c)).filter(|c| c.flags & flags::SLACK != 0).map(|c| c.alloc).sum()
    }

    #[test]
    fn rescans_show_what_the_cleaning_commands_did() {
        const SXS: &str = "C:\\Windows\\WinSxS";
        const DOCKER: &str = "C:\\Users\\sam\\AppData\\Local\\Docker\\wsl\\disk\\docker_data.vhdx";
        const DOCS: &str = "C:\\Users\\sam\\Documents";
        const UV_WIN: &str = "C:\\Users\\sam\\AppData\\Local\\uv\\cache";
        const UV_WSL: &str = "\\\\wsl.localhost\\Ubuntu-24.04\\home\\sam\\.cache\\uv";
        const CONDA: &str = "\\\\wsl.localhost\\Ubuntu-24.04\\home\\sam\\miniconda3\\pkgs";
        let (mut t, env) = build(42);
        let vhdx = env.wsl[0].vhdx.as_str();
        let used = t.used();
        // the component store loses its older superseded backups, not its links into System32
        let backup = t.resolve("C:\\Windows\\WinSxS\\Backup").unwrap();
        let old: u64 = t.children(backup).iter().map(|&c| t.node(c)).filter(|c| c.mtime < NOW - 300 * DAY).map(|c| c.alloc).sum();
        assert!(old > 0 && old < t.node(backup).alloc);
        let r = rescan_paths(&mut t, &[SXS]);
        assert_eq!(r[0].before - r[0].after, old);
        assert_eq!(t.used(), used - old);
        let used = t.used();
        let r = rescan_paths(&mut t, &[DOCKER]);
        assert_eq!((r[0].before, r[0].after), (64 * GB + 300 * MB, 29 * GB + 700 * MB));
        assert_eq!(t.used(), used - r[0].before + r[0].after);
        let r = rescan_paths(&mut t, &[DOCS]);
        assert_eq!(r[0].before, r[0].after);
        // uv caches on both sides: pruned; inside the disk the bytes become unused space
        let (used, unused) = (t.used(), slack(&t, vhdx));
        let r = rescan_paths(&mut t, &[UV_WIN, UV_WSL]);
        assert!(r.iter().all(|r| r.after < r.before && r.linked == 0), "{r:?}");
        assert_eq!(t.used(), used - (r[0].before - r[0].after));
        assert_eq!(slack(&t, vhdx), unused + r[1].before - r[1].after);
        // conda's tarballs go, the extracted packages stay
        let unused = slack(&t, vhdx);
        let r = rescan_paths(&mut t, &[CONDA]);
        assert!(r[0].after < r[0].before && r[0].after > r[0].before / 2, "{r:?}");
        assert_eq!(slack(&t, vhdx), unused + r[0].before - r[0].after);
        // the WSL disk compacted: no unused space left inside
        let (used, unused) = (t.used(), slack(&t, vhdx));
        assert!(unused > 0);
        let r = rescan_paths(&mut t, &[vhdx]);
        assert_eq!(r[0].before - r[0].after, unused);
        assert_eq!((t.used(), slack(&t, vhdx)), (used - unused, 0));
        // a second time nothing changes
        let (used, nodes) = (t.used(), t.nodes.len());
        let r = rescan_paths(&mut t, &[SXS, DOCKER, DOCS, UV_WIN, UV_WSL, CONDA, vhdx]);
        assert!(r.iter().all(|r| r.before == r.after), "{r:?}");
        assert_eq!((t.used(), t.nodes.len()), (used, nodes));
    }

    #[test]
    fn rescans_show_what_some_commands_do() {
        let (mut t, env) = build(42);
        let compact = crate::insights::compact_script("Ubuntu-24.04", &env.wsl[0].vhdx);
        for c in [
            compact.as_str(),
            "Dism.exe /Online /Cleanup-Image /StartComponentCleanup",
            "uv cache prune --cache-dir '/home/sam/.cache/uv'",
            "CONDA_PKGS_DIRS=x conda clean --all -y",
        ] {
            assert!(shows(c), "{c}");
        }
        for c in ["docker system df -v", "docker builder prune -f", "hf cache ls", "pnpm store prune --store-dir x", "uv cache clean"] {
            assert!(!shows(c), "{c}");
        }
        // the places of the others, a rescan finds as they were
        let (used, files) = (t.used(), t.node(t.root).files);
        let r = rescan_paths(&mut t, &["C:\\Users\\sam\\.pnpm-store", "C:\\Users\\sam\\npm-cache", "\\\\wsl.localhost\\Ubuntu-24.04\\home\\sam\\.cache\\huggingface"]);
        assert!(r.iter().all(|r| r.before == r.after), "{r:?}");
        assert_eq!((t.used(), t.node(t.root).files), (used, files));
    }

    #[test]
    fn pruned_docker_has_nothing_reclaimable() {
        let df = build(42).1.docker.expect("demo docker");
        let p = docker_pruned(&df);
        assert_eq!((p.images, p.build_cache, p.volumes), (df.images - df.images_reclaimable, 0, df.volumes - df.volumes_reclaimable));
        assert_eq!(p.images_reclaimable + p.containers_reclaimable + p.volumes_reclaimable + p.build_cache_reclaimable, 0);
        let again = docker_pruned(&p);
        assert_eq!((again.images, again.containers, again.volumes, again.build_cache), (p.images, p.containers, p.volumes, p.build_cache));
    }

    #[test]
    fn scan_parts_grafted_are_the_demo() {
        let (full, env) = super::build(42);
        let (mut t, inner) = super::scan_parts(42);
        assert!(t.grafts.is_empty());
        let vhdx = t.resolve(&env.wsl[0].vhdx).unwrap();
        t.graft(vhdx, &inner, "Ubuntu-24.04");
        assert_eq!((t.used(), t.node(t.root).files, t.info.free_bytes), (full.used(), full.node(full.root).files, full.info.free_bytes));
        let home = "\\\\wsl.localhost\\Ubuntu-24.04\\home\\sam";
        assert_eq!(t.resolve(home).map(|n| t.node(n).alloc), full.resolve(home).map(|n| full.node(n).alloc));
        // looked inside again: the same, and after compacting the disk no unused space comes back
        let mut again = full.clone();
        let disk = again.resolve(&env.wsl[0].vhdx).unwrap();
        again.graft(disk, &super::wsl_interior(42), "Ubuntu-24.04");
        assert_eq!((again.used(), again.node(again.root).files), (full.used(), full.node(full.root).files));
        let disk = again.resolve(&env.wsl[0].vhdx).unwrap();
        let fresh = super::rescan(&again, &[env.wsl[0].vhdx.clone()]);
        again.splice(&[(&fresh, &[(disk, fresh.find_child_exact(fresh.root, &env.wsl[0].vhdx))])]);
        let disk = again.resolve(&env.wsl[0].vhdx).unwrap();
        again.graft(disk, &super::wsl_interior(42), "Ubuntu-24.04");
        let disk = again.resolve(&env.wsl[0].vhdx).unwrap();
        let inside: u64 = again.children(disk).iter().map(|&c| again.node(c)).filter(|c| c.flags & flags::DELETED == 0).map(|c| c.alloc).sum();
        assert_eq!(inside, again.node(disk).alloc);
    }

    #[test]
    fn a_file_linked_into_several_places_is_freed_with_its_last_link() {
        let (mut t, _) = super::build(42);
        let cache = t.resolve("C:\\Users\\sam\\AppData\\Local\\uv\\cache").unwrap();
        let envs = ["vision-lab", "pose-coach", "pdf-pipeline", "voice-agent", "wakeword-satellite", "photogrammetry-rack"];
        let envs: Vec<u32> = envs.iter().map(|p| t.resolve(&format!("C:\\Users\\sam\\code\\{p}\\.venv")).unwrap()).collect();
        let (cache_alone, alone): (u64, Vec<u64>) = (t.exclusive_alloc(cache), envs.iter().map(|&v| t.exclusive_alloc(v)).collect());
        // the torch libraries of the cache are in every environment: they go
        // with the last of their links, whichever that is
        let mut got = t.remove_subtree(cache);
        for &v in &envs[1..] {
            got += t.remove_subtree(v);
        }
        assert_eq!(got, cache_alone + alone[1..].iter().sum::<u64>());
        assert_eq!(t.remove_subtree(envs[0]), alone[0] + 3100 * super::MB);
    }
}
