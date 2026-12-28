//! Inventory reports of a folder, a drive or the whole system, for extending
//! the knowledge base; written to the data folder next to the diagnostics.

use crate::app::{Msg, StrataApp};
use crate::cleanlog;
use crate::platform;
use crate::state::VolKind;
use serde::Serialize;
use serde_json::ser::{CompactFormatter, Formatter, PrettyFormatter};
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;
use strata_core::fmt;
use strata_core::insights::{self, kb, Env, WslDistro};
use strata_core::inventory::{inventory, Anon, Inventory, Limits};
use strata_core::tree::Tree;

/// What a report covers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReportScope {
    /// A folder of a volume: (volume, node).
    Folder(usize, u32),
    /// A whole volume tab: a drive, or the folder the tab scanned.
    Drive(usize),
    /// Every scanned volume and the system around them.
    System,
}

/// Hover text of the menu entries.
/// The hover text of "Export … report" for a drive, a folder or a disk image (`VolKind::noun`).
pub fn tip(of: &str) -> String {
    format!(
        "Saves a JSON inventory of this {of} that helps Strata recognize more: file types, matched rules and the folders it cannot identify yet. \
         Sizes, folder names, file name patterns and paths only."
    )
}

/// Version of the report's layout, for the tools that read it.
const SCHEMA: u32 = 2;

/// Environment variables that move tool caches away from where the rules
/// look; the only variables a report names.
const CACHE_ENV: &[&str] = &[
    "HF_HOME",
    "HF_HUB_CACHE",
    "TRANSFORMERS_CACHE",
    "TORCH_HOME",
    "XDG_CACHE_HOME",
    "PIP_CACHE_DIR",
    "UV_CACHE_DIR",
    "POETRY_CACHE_DIR",
    "CONDA_PKGS_DIRS",
    "npm_config_cache",
    "YARN_CACHE_FOLDER",
    "PNPM_HOME",
    "BUN_INSTALL",
    "CARGO_HOME",
    "RUSTUP_HOME",
    "GOPATH",
    "GOMODCACHE",
    "GRADLE_USER_HOME",
    "NUGET_PACKAGES",
    "OLLAMA_MODELS",
    "ANDROID_HOME",
    "ANDROID_SDK_ROOT",
];

/// One volume's part of a report.
#[derive(Serialize)]
struct Part {
    volume: String,
    analysis_ms: u64,
    inventory_ms: u64,
    #[serde(flatten)]
    inventory: Inventory,
}

/// The report file.
#[derive(Serialize)]
struct Doc {
    app: &'static str,
    version: &'static str,
    schema: u32,
    report: &'static str,
    exported_at: i64,
    exported_local: String,
    utc_offset_min: i64,
    anonymized: bool,
    limits: Limits,
    system: serde_json::Value,
    inventories: Vec<Part>,
}

/// Indented JSON with every row of an inventory's lists on a line of its own:
/// a drive has hundreds, and indenting what is in them doubles the file.
struct RowLines {
    pretty: PrettyFormatter<'static>,
    /// Lists and objects open.
    depth: usize,
}

impl RowLines {
    /// The document, its inventories, one of them, a list in it.
    const INDENTED: usize = 4;

    fn inline(&self) -> bool {
        self.depth > Self::INDENTED
    }
}

/// Passes each call to the formatter in charge at the current depth.
macro_rules! by_depth {
    ($($name:ident($($first:ident)?) $(open $open:literal)? $(close $close:literal)?;)*) => {$(
        fn $name<W: ?Sized + Write>(&mut self, w: &mut W $(, $first: bool)?) -> io::Result<()> {
            $(self.depth += $open;)?
            let r = if self.inline() { CompactFormatter.$name(w $(, $first)?) } else { self.pretty.$name(w $(, $first)?) };
            $(self.depth -= $close;)?
            r
        }
    )*};
}

impl Formatter for RowLines {
    by_depth! {
        begin_array() open 1;
        end_array() close 1;
        begin_array_value(first);
        end_array_value();
        begin_object() open 1;
        end_object() close 1;
        begin_object_key(first);
        begin_object_value();
        end_object_value();
    }
}

/// The text of the report file.
fn to_json(doc: &Doc) -> Result<String, String> {
    let mut out = Vec::new();
    let rows = RowLines { pretty: PrettyFormatter::new(), depth: 0 };
    doc.serialize(&mut serde_json::Serializer::with_formatter(&mut out, rows)).map_err(|e| e.to_string())?;
    String::from_utf8(out).map_err(|e| e.to_string())
}

/// The part of a file name taken from a volume or folder name: letters,
/// digits, `.`, `_` and `-`, at most `max` of them.
fn file_tag(s: &str, max: usize) -> String {
    let t: String = s.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')).take(max).collect();
    t.trim_matches(['.', '-']).to_string()
}

/// `strata-<kind>-report[-<tag>]`, the start of the file name.
fn file_prefix(kind: &str, tag: &str) -> String {
    if tag.is_empty() {
        format!("strata-{kind}-report")
    } else {
        format!("strata-{kind}-report-{tag}")
    }
}

/// The last folder of a path.
fn last_segment(p: &str) -> &str {
    let p = p.trim_end_matches(['\\', '/']);
    p.rsplit(['\\', '/']).next().unwrap_or(p)
}

/// Fills in the inventory of each job: (volume name, tree, analysis env, scope).
fn build(mut doc: Doc, jobs: Vec<(String, Arc<Tree>, Env, u32)>, anon: &mut Anon) -> Doc {
    for (volume, t, env, scope) in jobs {
        let a = insights::analyze(&t, &env);
        let t0 = Instant::now();
        let inv = inventory(&t, scope, &a, &doc.limits, env.now, anon);
        doc.inventories.push(Part { volume, analysis_ms: a.ms, inventory_ms: t0.elapsed().as_millis() as u64, inventory: inv });
    }
    doc
}

/// The cache variables of `get` that are set, user names replaced.
fn cache_env(get: impl Fn(&str) -> Option<String>, anon: &mut Anon) -> serde_json::Map<String, serde_json::Value> {
    CACHE_ENV.iter().filter_map(|&k| get(k).filter(|v| !v.trim().is_empty()).map(|v| (k.to_string(), anon.path(&v).into()))).collect()
}

impl StrataApp {
    /// Writes a report on a worker thread; a spinner toast shows until it is saved.
    pub(crate) fn start_report(&mut self, what: ReportScope) {
        if self.report_busy {
            self.toast("A report is being written".into(), false);
            return;
        }
        let vis: Vec<usize> = match what {
            ReportScope::Folder(vi, _) | ReportScope::Drive(vi) => vec![vi],
            ReportScope::System => (0..self.vols.len()).filter(|&i| !self.vols[i].hidden).collect(),
        };
        let mut anon = self.anon();
        let mut jobs = Vec::new();
        for vi in vis {
            let Some(t) = self.vols.get(vi).and_then(|v| v.tree.clone()).filter(|t| !t.is_empty()) else {
                continue;
            };
            let scope = match what {
                ReportScope::Folder(_, n) if (n as usize) < t.len() => n,
                _ => t.root,
            };
            // every rule that matches counts, whatever the insights show
            let mut env = self.analysis_env(vi);
            env.min_bytes = 1;
            env.excluded.clear();
            jobs.push((vi, t, env, scope));
        }
        if jobs.is_empty() && what != ReportScope::System {
            self.toast("Scan the drive first".into(), false);
            return;
        }
        let (title, kind, tag) = match what {
            ReportScope::Folder(..) => {
                let (_, t, _, n) = &jobs[0];
                ("Folder report", "folder", file_tag(last_segment(&anon.path(&t.path(*n))), 32))
            }
            ReportScope::Drive(vi) if self.vols[vi].kind == VolKind::Folder => ("Folder report", "folder", file_tag(last_segment(&anon.path(&self.vols[vi].root_path)), 32)),
            ReportScope::Drive(vi) if self.vols[vi].kind == VolKind::Image => ("Disk image report", "image", file_tag(&self.vols[vi].name, 32)),
            ReportScope::Drive(vi) => ("Drive report", "drive", file_tag(&self.vols[vi].name, 32)),
            ReportScope::System => ("System report", "system", String::new()),
        };
        let prefix = file_prefix(kind, &tag);
        let system = self.system_json(&mut anon);
        let jobs: Vec<_> = jobs.into_iter().map(|(vi, t, env, scope)| (anon.path(&self.vols[vi].name), t, env, scope)).collect();
        let offset = cleanlog::utc_offset();
        let now = fmt::now_secs();
        let head = Doc {
            app: "Strata",
            version: env!("CARGO_PKG_VERSION"),
            schema: SCHEMA,
            report: kind,
            exported_at: now,
            exported_local: cleanlog::when(now, offset),
            utc_offset_min: offset,
            anonymized: anon.on,
            limits: Limits::default(),
            system,
            inventories: Vec::new(),
        };
        self.report_busy = true;
        self.toast_busy(format!("Writing the {}…", title.to_lowercase()));
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        let spawned = std::thread::Builder::new().name("report".into()).spawn(move || {
            platform::background_priority();
            let work = std::panic::AssertUnwindSafe(move || to_json(&build(head, jobs, &mut anon)).and_then(|j| cleanlog::save_text(&prefix, &j)));
            // a failure ends the spinner too
            let r = std::panic::catch_unwind(work).unwrap_or_else(|_| Err("internal error while building the report".into()));
            let _ = tx.send(Msg::Report(title, r));
            ctx.request_repaint();
        });
        if let Err(e) = spawned {
            self.report_done(title, Err(e.to_string()));
        }
    }

    /// What replaces the names in files meant for others: it knows everyone with
    /// a profile on this PC or on a scanned volume, the user running Strata
    /// first, who becomes <user1>.
    pub(crate) fn anon(&self) -> Anon {
        let mut anon = Anon::new(self.settings.anonymize_reports);
        let users = if self.demo { self.vols.iter().filter_map(|v| v.env.user.clone()).collect() } else { platform::user_names() };
        for u in users {
            anon.learn(&u);
        }
        for t in self.vols.iter().filter_map(|v| v.tree.as_ref()) {
            anon.seed(t);
        }
        anon
    }

    /// A report finished: the spinner goes, the file is shown or the error said.
    pub(crate) fn report_done(&mut self, title: &str, r: Result<PathBuf, String>) {
        self.report_busy = false;
        self.toasts.retain(|t| !t.spin);
        match r {
            Ok(p) => self.saved(title, p),
            Err(e) => self.toast(format!("Could not save the {}: {e}", title.to_lowercase()), false),
        }
    }

    /// The machine around the scans: Windows, volumes, WSL, Docker, the rules
    /// Strata has and where tool caches were moved to.
    pub(crate) fn system_json(&self, anon: &mut Anon) -> serde_json::Value {
        let distros: Vec<WslDistro> = self.distros.iter().map(|d| WslDistro { vhdx: anon.path(&d.vhdx), ..d.clone() }).collect();
        // the host's variables say nothing about the demo machine
        let mut volumes = serde_json::Value::Array(self.volumes_json());
        anon.json(&mut volumes, cleanlog::OWN_WORDS);
        let cache_env = if self.demo { serde_json::Map::new() } else { cache_env(|k| std::env::var(k).ok(), anon) };
        serde_json::json!({
            "os": cleanlog::os_info(),
            "elevated": self.elevated,
            "demo": self.demo,
            "ram": self.ram,
            "threads": std::thread::available_parallelism().map_or(1, |n| n.get()),
            "data_dir": anon.path(&platform::data_dir().to_string_lossy()),
            "volumes": volumes,
            "wsl_distros": distros,
            "docker": self.docker,
            "steam_games": self.games.len(),
            "kb": {
                "groups": kb::GROUPS.len(),
                "locations": kb::LOCATIONS.len(),
                "names": kb::NAMES.len(),
                "named": kb::NAMED.len(),
            },
            "settings": {
                "min_insight_mb": self.settings.min_insight_mb,
                "wsl_cards": format!("{:?}", self.settings.wsl_cards),
                "excluded": self.settings.excluded.len(),
            },
            "cache_env": cache_env,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_names_name_the_scope() {
        assert_eq!(file_prefix("drive", &file_tag("C:", 32)), "strata-drive-report-C");
        assert_eq!(file_prefix("system", ""), "strata-system-report");
        assert_eq!(file_prefix("folder", &file_tag(".cache", 32)), "strata-folder-report-cache");
        assert_eq!(file_tag("<user1>", 32), "user1");
        assert_eq!(file_tag("Program Files (x86)", 32), "ProgramFilesx86");
        assert_eq!(file_tag("Ünïcode ✓ name", 32), "ncodename");
        assert_eq!(file_tag(&"a".repeat(40), 32).len(), 32);
        // nothing usable left: no tag at all
        assert_eq!(file_prefix("folder", &file_tag("..", 32)), "strata-folder-report");
        assert_eq!(last_segment("C:\\Users\\<user1>\\code\\"), "code");
        assert_eq!(last_segment("\\\\wsl.localhost\\Ubuntu\\home\\<user1>/proj"), "proj");
        assert_eq!(last_segment("D:"), "D:");
    }

    #[test]
    fn a_report_is_one_flat_anonymized_document() {
        let (t, env) = strata_core::demo::build(42);
        let t = Arc::new(t);
        let mut anon = Anon::new(true);
        anon.learn("sam");
        anon.seed(&t);
        let head = Doc {
            app: "Strata",
            version: "0",
            schema: SCHEMA,
            report: "drive",
            exported_at: 0,
            exported_local: String::new(),
            utc_offset_min: 0,
            anonymized: true,
            limits: Limits::default(),
            system: serde_json::json!({}),
            inventories: Vec::new(),
        };
        let scope = t.resolve("C:\\Users\\sam\\code").unwrap();
        let jobs = vec![("C:".to_string(), t.clone(), Env { min_bytes: 1, ..env.clone() }, t.root), ("C:".to_string(), t.clone(), Env { min_bytes: 1, ..env }, scope)];
        let mut doc = build(head, jobs, &mut anon);
        let raw = to_json(&doc).unwrap();
        // the volume and the inventory's own fields side by side, in their order
        let v: serde_json::Value = serde_json::from_str(&raw).unwrap();
        let parts = v["inventories"].as_array().unwrap();
        assert_eq!(parts.len(), 2);
        assert_eq!((v["schema"].as_u64(), v["limits"]["exts"].as_u64()), (Some(2), Some(150)));
        assert_eq!(parts[0]["volume"], "C:");
        assert_eq!(parts[1]["path"], "C:\\Users\\<user1>\\code");
        // laid out by row, the content is the plain one
        assert_eq!(v, serde_json::to_value(&doc).unwrap());
        let rows = raw.lines().filter(|l| l.starts_with("        {\"")).count();
        let lists = parts.iter().flat_map(|p| p.as_object().unwrap().values()).filter_map(|x| x.as_array());
        assert_eq!(rows, lists.map(Vec::len).sum::<usize>());
        assert_eq!(parts[0]["folder"]["path"], "C:\\");
        assert_eq!(parts[1]["folder"]["files"], parts[1]["files"]);
        for k in ["extensions", "unknown_extensions", "rules", "insights", "unmatched", "names", "kinds", "flags"] {
            assert!(parts[0][k].as_array().is_some_and(|a| !a.is_empty()), "{k}");
        }
        assert!(raw.find("\"volume\"").unwrap() < raw.find("\"path\"").unwrap());
        assert!(parts[1]["files"].as_u64().unwrap() < parts[0]["files"].as_u64().unwrap());
        for needle in ["\\\\sam\\\\", "/sam/", "\"sam\""] {
            assert!(!raw.to_lowercase().contains(needle), "{needle}");
        }
        // the demo drive alone, more than a million files
        doc.inventories.truncate(1);
        let size = to_json(&doc).unwrap().len();
        assert!(size < 256 * 1024, "{size} bytes");
    }

    #[test]
    fn only_cache_variables_are_named() {
        let get = |k: &str| match k {
            "HF_HOME" => Some("D:\\Users\\sam\\hf".to_string()),
            "UV_CACHE_DIR" => Some("  ".to_string()),
            "PATH" | "API_TOKEN" | "USERNAME" => Some("secret".to_string()),
            _ => None,
        };
        let mut anon = Anon::new(true);
        anon.learn("sam");
        let m = cache_env(get, &mut anon);
        assert_eq!(m.len(), 1, "{m:?}");
        assert_eq!(m["HF_HOME"], "D:\\Users\\<user1>\\hf");
        let mut off = Anon::new(false);
        assert_eq!(cache_env(get, &mut off)["HF_HOME"], "D:\\Users\\sam\\hf");
    }
}
