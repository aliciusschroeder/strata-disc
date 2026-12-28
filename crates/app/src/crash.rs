//! Crash reports: a panic, a window that cannot be created and a run that
//! ended without closing each leave a `strata-crash-<date>.json` in the data
//! folder, and the next start offers it. Nothing is sent.
//!
//! While Strata runs it keeps a file `running-<pid>-<start>.json` open that
//! nobody else can write or delete: what it is doing, what it did last, and the
//! reports it wrote. Closing removes the file unless there are reports to
//! offer. One left behind that no process holds tells the next start of a
//! crash in native code, a hang that was ended, or a kill, which no panic hook
//! sees.

use crate::app::StrataApp;
use crate::{cleanlog, platform};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::any::Any;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::LazyLock;
use std::time::{Duration, Instant};
use strata_core::fmt;
use strata_core::inventory::Anon;
use strata_core::tree::Tree;

/// Version of the report's layout, for the tools that read it.
const SCHEMA: u32 = 1;
/// The latest events a report lists.
const KEEP_EVENTS: usize = 60;
/// Reports one run writes at most, besides that of the panic that ends it:
/// something that fails over and over does not fill the disk.
const MAX_REPORTS: u32 = 5;
const MAX_FRAMES: usize = 100;
/// An event or a job is a line, also when it is about thousands of places.
const MAX_EVENT: usize = 300;
/// An assertion can print whole structures.
const MAX_MESSAGE: usize = 8_000;

/// Something that happened, `t` seconds after the start.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Event {
    t: f64,
    what: String,
}

/// A run of Strata as its marker and its reports tell it.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Run {
    version: String,
    /// The commit a CI build was made from.
    commit: Option<String>,
    started_at: i64,
    elevated: bool,
    anonymized: bool,
    os: serde_json::Value,
    /// Work in progress.
    running: Vec<String>,
    /// Oldest first.
    events: Vec<Event>,
    /// File names of the reports written (in the marker only).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    reports: Vec<String>,
    /// It closed as it should (in the marker only).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    closed: bool,
    /// A panic with a report ended it (in the marker only).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    panicked: bool,
}

/// Where in the source it panicked.
#[derive(Serialize)]
struct Place {
    file: String,
    line: u32,
    column: u32,
}

/// A return address. `offset` is from the start of the module, which is what
/// the symbols resolve (`tools/symbolize.py`).
#[derive(Serialize)]
struct Frame {
    address: String,
    module: String,
    offset: String,
}

/// The report file.
#[derive(Serialize)]
struct Report {
    app: &'static str,
    schema: u32,
    report: &'static str,
    /// `panic`, `start` (no window) or `no-exit` (ended without closing).
    kind: &'static str,
    reported_at: i64,
    reported_local: String,
    utc_offset_min: i64,
    message: String,
    location: Option<Place>,
    thread: Option<String>,
    /// Where strata.exe was loaded.
    module_base: Option<String>,
    backtrace: Vec<Frame>,
    /// The PC was restarted after the run's last sign of life (`no-exit`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pc_restarted: Option<bool>,
    #[serde(flatten)]
    run: Run,
}

struct State {
    run: Run,
    t0: Instant,
    seq: u64,
    running: Vec<(u64, String)>,
    events: VecDeque<Event>,
    reports: Vec<PathBuf>,
    marker: Option<Marker>,
    anon: Anon,
}

static STATE: LazyLock<Mutex<State>> = LazyLock::new(|| {
    let mut anon = Anon::new(true);
    if let Some(u) = platform::user_name() {
        anon.learn(&u);
    }
    let run = Run {
        version: env!("CARGO_PKG_VERSION").into(),
        commit: option_env!("GITHUB_SHA").map(str::to_string),
        started_at: fmt::now_secs(),
        elevated: platform::is_elevated(),
        os: cleanlog::os_info(),
        ..Default::default()
    };
    Mutex::new(State { run, t0: Instant::now(), seq: 0, running: Vec::new(), events: VecDeque::new(), reports: Vec::new(), marker: None, anon })
});

impl State {
    /// The run as it is now, names replaced.
    fn run(&mut self) -> Run {
        let anon = &mut self.anon;
        Run {
            anonymized: anon.on,
            running: self.running.iter().map(|(_, w)| anon.text(w)).collect(),
            events: self.events.iter().map(|e| Event { t: e.t, what: anon.text(&e.what) }).collect(),
            ..self.run.clone()
        }
    }

    fn event(&mut self, what: String) {
        if self.events.len() >= KEEP_EVENTS {
            self.events.pop_front();
        }
        let t = (self.t0.elapsed().as_secs_f64() * 10.0).round() / 10.0;
        self.events.push_back(Event { t, what: line(what) });
        self.mark(false);
    }

    /// Brings the marker up to date, if there is one.
    fn mark(&mut self, closed: bool) {
        if self.marker.is_none() {
            return;
        }
        let reports = self.reports.iter().filter_map(|p| Some(p.file_name()?.to_string_lossy().into_owned())).collect();
        let run = Run { reports, closed, ..self.run() };
        if let Some(m) = &mut self.marker {
            m.write(&run);
        }
    }

    /// Saves a report and notes it in the marker, for the next start to offer.
    fn save(&mut self, mut r: Report) -> Result<PathBuf, String> {
        r.message = self.anon.text(&r.message);
        r.thread = r.thread.map(|t| self.anon.text(&t));
        r.location = r.location.map(|l| Place { file: source(&l.file, &mut self.anon), ..l });
        r.run = self.run();
        let p = cleanlog::save_json("strata-crash", &r)?;
        self.reports.push(p.clone());
        if self.marker.is_none() {
            self.marker = Marker::create(&platform::data_dir(), self.run.started_at);
        }
        self.mark(false);
        Ok(p)
    }
}

/// `s`, cut if it is long.
fn line(s: String) -> String {
    match s.char_indices().nth(MAX_EVENT) {
        Some((at, _)) => format!("{}…", &s[..at]),
        None => s,
    }
}

/// A source file as the compiler recorded it. Strata's own are relative and
/// name nobody; those of its dependencies lie in the builder's home folder.
fn source(file: &str, anon: &mut Anon) -> String {
    if file.starts_with(['/', '\\']) || strata_core::launch::drive_letter(file).is_some() {
        anon.path(file)
    } else {
        file.to_string()
    }
}

fn report(kind: &'static str, message: String) -> Report {
    let (now, offset) = (fmt::now_secs(), cleanlog::utc_offset());
    Report {
        app: "Strata",
        schema: SCHEMA,
        report: "crash",
        kind,
        reported_at: now,
        reported_local: cleanlog::when(now, offset),
        utc_offset_min: offset,
        message,
        location: None,
        thread: None,
        module_base: None,
        backtrace: Vec::new(),
        pc_restarted: None,
        run: Run::default(),
    }
}

// ---------------------------------------------------------------------------
// Panics

/// Writes a report of every panic, on whatever thread and whether or not it is
/// caught. The first thing `main` does.
pub fn install() {
    let before = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        before(info);
        on_panic(info);
    }));
    LazyLock::force(&STATE);
}

/// Runs while the thread panics: a panic in here would end the process at once.
fn on_panic(info: &std::panic::PanicHookInfo<'_>) {
    static COUNT: AtomicU32 = AtomicU32::new(0);
    let thread = std::thread::current().name().map(str::to_string);
    // one on the window's thread ends the run
    let ends = thread.as_deref() == Some("main");
    if !ends && COUNT.fetch_add(1, Ordering::Relaxed) >= MAX_REPORTS {
        return;
    }
    let (module_base, backtrace) = win::stack();
    let r = Report {
        location: info.location().map(|l| Place { file: l.file().into(), line: l.line(), column: l.column() }),
        thread,
        module_base,
        backtrace,
        ..report("panic", text_of(info.payload()).chars().take(MAX_MESSAGE).collect())
    };
    // held elsewhere only for moments, unless it is this thread that panicked with it
    if let Some(mut st) = STATE.try_lock_for(Duration::from_secs(2)) {
        if st.save(r).is_ok() && ends {
            st.run.panicked = true;
            st.mark(false);
        }
    }
}

fn text_of(payload: &(dyn Any + Send)) -> &str {
    let s = payload.downcast_ref::<&str>().copied();
    s.or_else(|| payload.downcast_ref::<String>().map(String::as_str)).unwrap_or("(no message)")
}

/// Runs `work`; a panic in it, reported by the hook, becomes the reason it failed.
pub fn caught<T>(work: impl FnOnce() -> T) -> Result<T, String> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)).map_err(|p| {
        let first = text_of(&*p).lines().next().unwrap_or_default();
        let cut: String = first.chars().take(160).collect();
        format!("internal error: {cut}{}", if cut.len() < first.len() { "…" } else { "" })
    })
}

// ---------------------------------------------------------------------------
// What Strata is doing

/// Work a report lists as running until this is dropped.
pub struct Job {
    id: u64,
    what: String,
    how: Option<String>,
}

pub fn job(what: impl Into<String>) -> Job {
    let what = line(what.into());
    let mut st = STATE.lock();
    st.seq += 1;
    let id = st.seq;
    st.running.push((id, what.clone()));
    st.event(format!("{what}: started"));
    Job { id, what, how: None }
}

impl Job {
    /// Notes how it went.
    pub fn done(mut self, how: impl Into<String>) {
        self.how = Some(how.into());
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        let how = self.how.take().unwrap_or_else(|| if std::thread::panicking() { "broke off" } else { "finished" }.into());
        let mut st = STATE.lock();
        st.running.retain(|r| r.0 != self.id);
        st.event(format!("{}: {how}", self.what));
    }
}

/// Runs a scan as a job; a panic in it is an answer like any other failure.
pub fn scan(what: String, work: impl FnOnce() -> Result<Tree, String>) -> Result<Tree, String> {
    caught(|| {
        let job = job(what);
        test_point("scan");
        let r = work();
        job.done(match &r {
            Ok(t) => format!("{} entries in {}", fmt::count(t.len() as u64), fmt::duration_ms(t.info.scan_ms)),
            Err(e) => e.clone(),
        });
        r
    })
    .unwrap_or_else(Err)
}

/// Learns the user names of a scanned tree, as its folder report would.
pub fn learn_users(t: &Tree) {
    STATE.lock().anon.seed(t);
}

/// Whether names are replaced (the reports' setting).
pub fn anonymize(on: bool) {
    STATE.lock().anon.on = on;
}

// ---------------------------------------------------------------------------
// From the start to the end

static WINDOW_UP: AtomicBool = AtomicBool::new(false);

/// Strata is about to open its window: from here on, ending without `finish` is noticed.
pub fn begin(anonymized: bool) {
    let mut st = STATE.lock();
    st.anon.on = anonymized;
    if st.marker.is_none() {
        st.marker = Marker::create(&platform::data_dir(), st.run.started_at);
    }
    st.event("window: opening".into());
}

/// The first frame was drawn. Returns what earlier runs left to offer.
pub fn window_up(hwnd: Option<isize>) -> Option<Offer> {
    WINDOW_UP.store(true, Ordering::Relaxed);
    if let Some(h) = hwnd {
        win::watch_session_end(h);
    }
    STATE.lock().event("window: open".into());
    let dir = platform::data_dir();
    let o = offer(&dir, Marker::take_ended(&dir));
    if let Some(o) = &o {
        STATE.lock().event(format!("crash reports offered: {}", o.reports.len()));
    }
    o
}

/// Strata closes as it should. Its marker stays if it wrote reports nobody was told of.
pub fn finish() {
    let mut st = STATE.lock();
    st.mark(true);
    let told = st.reports.is_empty();
    if let Some(m) = st.marker.take().filter(|_| told) {
        m.remove();
    }
}

/// The window could not be created, or its loop ended with an error or a
/// panic before anything was drawn: there is no console to tell, so a message
/// box does.
pub fn start_failed(why: &str, panicked: bool) {
    let mut st = STATE.lock();
    let saved = match st.reports.last() {
        Some(p) if panicked => Ok(p.clone()),
        _ => st.save(report("start", why.into())),
    };
    // told here and now: nothing is left for the next start to offer
    st.reports.clear();
    st.mark(true);
    if let Some(m) = st.marker.take() {
        m.remove();
    }
    drop(st);
    platform::error_box("Strata", &start_text(why, WINDOW_UP.load(Ordering::Relaxed), &saved));
}

fn start_text(why: &str, up: bool, saved: &Result<PathBuf, String>) -> String {
    let what = if up { "Strata had to close." } else { "Strata could not open its window." };
    let hint = if up { "" } else { "\n\nStrata draws with OpenGL; a missing or outdated graphics driver is the usual cause." };
    let file = match saved {
        Ok(p) => format!("A report was saved on this PC; nothing was sent:\n{}", p.display()),
        Err(e) => format!("A report could not be saved: {e}"),
    };
    format!("{what}\n\n{why}{hint}\n\n{file}")
}

/// Whether anything was drawn yet.
pub fn is_window_up() -> bool {
    WINDOW_UP.load(Ordering::Relaxed)
}

// ---------------------------------------------------------------------------
// The marker

struct Marker {
    file: std::fs::File,
    path: PathBuf,
}

/// The marker of a run that is over.
struct Ended {
    run: Run,
    /// Unix seconds of its last change.
    seen: i64,
}

const MARKER: &str = "running-";

impl Marker {
    /// Held with others allowed to read only: whether its process still runs
    /// is whether the file can be had, whatever became of the process id.
    fn create(dir: &Path, started: i64) -> Option<Marker> {
        std::fs::create_dir_all(dir).ok()?;
        let path = dir.join(format!("{MARKER}{}-{started}.json", std::process::id()));
        let mut o = std::fs::OpenOptions::new();
        o.read(true).write(true).create(true).truncate(false);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            const FILE_SHARE_READ: u32 = 1;
            o.share_mode(FILE_SHARE_READ);
        }
        Some(Marker { file: o.open(&path).ok()?, path })
    }

    /// The new text goes over the old one, whose rest is cut off after: ended
    /// in between, the file still starts with a whole one.
    fn write(&mut self, run: &Run) {
        use std::io::{Seek, Write};
        let Ok(text) = serde_json::to_vec(run) else {
            return;
        };
        let _ = self.file.rewind().and_then(|()| self.file.write_all(&text)).and_then(|()| self.file.set_len(text.len() as u64));
    }

    /// Marked as closed before: a virus scanner reading it can keep it from going.
    fn remove(self) {
        drop(self.file);
        let _ = std::fs::remove_file(self.path);
    }

    /// The markers no process holds, which are gone after this.
    fn take_ended(dir: &Path) -> Vec<Ended> {
        let Ok(dir) = std::fs::read_dir(dir) else {
            return Vec::new();
        };
        let markers = dir.flatten().filter(|e| e.file_name().to_str().is_some_and(|n| n.starts_with(MARKER) && n.ends_with(".json")));
        let mut ended: Vec<Ended> = markers.filter_map(|e| Self::take(&e.path())).collect();
        ended.sort_by_key(|e| e.seen);
        ended
    }

    /// Takes a marker for this process alone, which deletes it. None while its run goes on.
    #[cfg(windows)]
    fn take(p: &Path) -> Option<Ended> {
        use std::io::Read;
        use std::os::windows::fs::OpenOptionsExt;
        const GENERIC_READ: u32 = 0x8000_0000;
        const DELETE: u32 = 0x0001_0000;
        const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x0400_0000;
        let mut f = std::fs::OpenOptions::new().access_mode(GENERIC_READ | DELETE).share_mode(0).custom_flags(FILE_FLAG_DELETE_ON_CLOSE).open(p).ok()?;
        let changed = f.metadata().and_then(|m| m.modified()).ok()?;
        let seen = changed.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs() as i64;
        let mut text = String::new();
        let _ = f.read_to_string(&mut text);
        // the first value: the rest of an older one may follow. Without any, that the run ended is still known
        let run = serde_json::Deserializer::from_str(&text).into_iter().next().and_then(Result::ok).unwrap_or_default();
        Some(Ended { run, seen })
    }

    #[cfg(not(windows))]
    fn take(_: &Path) -> Option<Ended> {
        None
    }
}

// ---------------------------------------------------------------------------
// The offer

/// Reports of earlier runs, shown once.
#[derive(Debug, PartialEq)]
pub struct Offer {
    /// Oldest first.
    reports: Vec<PathBuf>,
    /// The latest of the runs did not close.
    crashed: bool,
}

/// What to tell of runs that are over; those that closed without a report
/// have no marker. A run that neither closed nor panicked gets its report here,
/// also if it wrote some of errors it went on after.
fn offer(dir: &Path, ended: Vec<Ended>) -> Option<Offer> {
    let mut o = Offer { reports: Vec::new(), crashed: false };
    for Ended { run, seen } in ended {
        o.crashed = !run.closed;
        let own: Vec<PathBuf> = run.reports.iter().filter_map(|n| Some(dir.join(Path::new(n).file_name()?))).filter(|p| p.is_file()).collect();
        o.reports.extend(own);
        if !run.closed && !run.panicked {
            let r = Report {
                pc_restarted: platform::up_since().map(|t| t > seen),
                run: Run { reports: Vec::new(), ..run },
                ..report(
                    "no-exit",
                    "Strata ended without closing and without an error of its own: it crashed in a driver or a system library, was ended while it hung, or the PC went down."
                        .into(),
                )
            };
            o.reports.extend(cleanlog::save_json("strata-crash", &r));
        }
    }
    (!o.reports.is_empty()).then_some(o)
}

impl Offer {
    fn text(&self) -> String {
        let what = if self.crashed { "Strata did not close properly last time." } else { "Strata ran into an internal error last time." };
        let n = self.reports.len();
        let saved = if n == 1 { "A crash report was".to_string() } else { format!("{n} crash reports were") };
        format!("{what} {saved} saved on this PC; nothing was sent.")
    }
}

impl StrataApp {
    /// The offer in a strip under the top bar, until it is answered.
    pub(crate) fn crash_offer_ui(&mut self, ui: &mut egui::Ui) {
        use crate::icons::{self, Icon};
        use crate::theme::{font, with_alpha};
        use crate::widgets;
        use egui::{vec2, Align, Align2, Layout, Sense};
        let Some(o) = &self.crash_offer else {
            return;
        };
        let pal = self.pal;
        let (mut show, mut dismiss) = (false, false);
        let frame = egui::Frame::new().fill(with_alpha(pal.review, 0.12)).inner_margin(egui::Margin::symmetric(16, 6));
        egui::Panel::top("crash-offer").frame(frame).show(ui, |ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                dismiss = widgets::button(ui, &pal, None, "Dismiss", 0, true).clicked();
                show = widgets::button(ui, &pal, Some(Icon::Folder), "Show report", 0, true).clicked();
                ui.add_space(8.0);
                let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 30.0), Sense::hover());
                icons::paint(ui.painter(), egui::Rect::from_center_size(r.left_center() + vec2(8.0, 0.0), vec2(16.0, 16.0)), Icon::Warning, pal.review);
                widgets::text_trunc(ui, r.left_center() + vec2(26.0, 0.0), Align2::LEFT_CENTER, &o.text(), font(13.0), pal.text, r.width() - 26.0);
            });
        });
        if show {
            if let Some(p) = o.reports.last() {
                platform::show_in_explorer(&p.to_string_lossy());
            }
        }
        if show || dismiss {
            self.crash_offer = None;
        }
    }
}

// ---------------------------------------------------------------------------
// Forced panics

static ARMED: Mutex<Option<String>> = Mutex::new(None);

/// `--crash-test=<where>`: the first time work gets to that `test_point`, it panics.
pub fn arm(at: Option<&str>) {
    *ARMED.lock() = at.map(str::to_string);
}

/// The message names the user and the account, to show that a report does not.
pub fn test_point(at: &str) {
    let hit = ARMED.lock().take_if(|a| a == at).is_some();
    if hit {
        panic!("crash test in {at}: {:?}, {}", platform::data_dir(), platform::user_sid().unwrap_or_default());
    }
}

// ---------------------------------------------------------------------------
// Windows

#[cfg(windows)]
mod win {
    use super::{Frame, MAX_FRAMES};
    use std::ffi::c_void;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{HMODULE, HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace;
    use windows::Win32::System::LibraryLoader::{
        GetModuleFileNameW, GetModuleHandleExW, GetModuleHandleW, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
    };
    use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
    use windows::Win32::UI::WindowsAndMessaging::WM_ENDSESSION;

    /// Where strata.exe is loaded, and the return addresses on this thread's stack.
    pub fn stack() -> (Option<String>, Vec<Frame>) {
        let mut at = [std::ptr::null_mut::<c_void>(); MAX_FRAMES];
        let n = unsafe { RtlCaptureStackBackTrace(1, &mut at, None) } as usize;
        let exe = unsafe { GetModuleHandleW(PCWSTR::null()) }.unwrap_or_default();
        let frames = at.iter().take(n).take_while(|a| !a.is_null()).map(|&a| frame(a, exe)).collect();
        (Some(format!("{:#x}", exe.0 as usize)), frames)
    }

    fn frame(a: *mut c_void, exe: HMODULE) -> Frame {
        let mut m = HMODULE::default();
        let flags = GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT;
        let known = unsafe { GetModuleHandleExW(flags, PCWSTR(a as *const u16), &mut m) }.is_ok();
        let module = match known {
            false => "?".to_string(),
            // by its own name, whatever the file is called
            true if m == exe => "strata.exe".to_string(),
            true => {
                let mut buf = [0u16; 512];
                let n = unsafe { GetModuleFileNameW(Some(m), &mut buf) } as usize;
                let path = String::from_utf16_lossy(buf.get(..n).unwrap_or_default());
                path.rsplit('\\').next().unwrap_or_default().to_string()
            }
        };
        Frame { address: format!("{:#x}", a as usize), module, offset: format!("{:#x}", (a as usize).wrapping_sub(m.0 as usize)) }
    }

    /// Windows ends programs at a sign-out or shutdown once their windows
    /// have heard of it, without closing them: that is no crash.
    pub fn watch_session_end(hwnd: isize) {
        unsafe extern "system" fn heard(h: HWND, msg: u32, w: WPARAM, l: LPARAM, _: usize, _: usize) -> LRESULT {
            if msg == WM_ENDSESSION && w.0 != 0 {
                super::finish();
            }
            unsafe { DefSubclassProc(h, msg, w, l) }
        }
        let _ = unsafe { SetWindowSubclass(HWND(hwnd as *mut _), Some(heard), 1, 0) };
    }
}

#[cfg(not(windows))]
mod win {
    pub fn stack() -> (Option<String>, Vec<super::Frame>) {
        (None, Vec::new())
    }

    pub fn watch_session_end(_: isize) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_panic_is_the_reason_work_failed() {
        assert_eq!(caught(|| 7), Ok(7));
        assert_eq!(caught(|| -> () { panic!("boom {}\nmore", 1) }), Err("internal error: boom 1".into()));
        assert_eq!(caught(|| -> () { std::panic::panic_any(5) }), Err("internal error: (no message)".into()));
        let long = caught(|| -> () { panic!("{}", "é".repeat(500)) }).unwrap_err();
        assert!(long.ends_with("é…") && long.chars().count() == 16 + 160 + 1, "{long}");
        assert_eq!(scan("scan of a test".into(), || panic!("bad record")).err().as_deref(), Some("internal error: bad record"));
        assert_eq!(scan("scan of a test".into(), || Err("cancelled".into())).err().as_deref(), Some("cancelled"));
    }

    #[test]
    fn work_is_listed_while_it_runs() {
        let lists = |what: &str| STATE.lock().run().running.iter().any(|r| r == what);
        let last = |what: &str| STATE.lock().events.iter().rev().find(|e| e.what.starts_with(what)).map(|e| e.what.clone());
        let j = job("work A");
        assert!(lists("work A"));
        j.done("3 things");
        assert!(!lists("work A"));
        assert_eq!(last("work A").as_deref(), Some("work A: 3 things"));
        let _ = caught(|| {
            let _job = job("work B");
            panic!("x");
        });
        assert!(!lists("work B"));
        assert_eq!(last("work B").as_deref(), Some("work B: broke off"));
    }

    #[test]
    fn sources_name_no_builder() {
        let mut an = Anon::new(true);
        // a user called like a folder of the source changes nothing there
        an.learn("app");
        assert_eq!(source("crates/app/src/app.rs", &mut an), "crates/app/src/app.rs");
        assert_eq!(source("/home/jane/.cargo/x.rs", &mut an), "/home/<user2>/.cargo/x.rs");
    }

    #[cfg(windows)]
    #[test]
    fn a_marker_tells_of_a_run_that_is_over() {
        let dir = std::env::temp_dir().join(format!("strata-marker-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let names = || std::fs::read_dir(&dir).unwrap().flatten().count();
        let mut m = Marker::create(&dir, 5).unwrap();
        m.write(&Run { version: "1".into(), events: vec![Event { t: 1.5, what: "a longer text".into() }], ..Default::default() });
        m.write(&Run { version: "2".into(), ..Default::default() });
        // the run goes on: its marker is nobody else's
        assert!(Marker::take_ended(&dir).is_empty());
        assert_eq!(names(), 1);
        // it ended without closing: taken once
        drop(m);
        let ended = Marker::take_ended(&dir);
        assert_eq!((ended.len(), ended[0].run.version.as_str(), ended[0].run.closed), (1, "2", false));
        drop(ended);
        assert_eq!((Marker::take_ended(&dir).len(), names()), (0, 0));
        // closed as it should: nothing stays
        Marker::create(&dir, 6).unwrap().remove();
        assert_eq!(names(), 0);
        // ended while it was written: the rest of the text before it does no harm
        std::fs::write(dir.join("settings.json"), b"{}").unwrap();
        std::fs::write(dir.join("running-1-1.json"), b"{\"version\":\"3\"}ion\":\"2 and more\"}").unwrap();
        assert_eq!(Marker::take_ended(&dir).iter().map(|e| e.run.version.as_str()).collect::<Vec<_>>(), ["3"]);
        std::fs::write(dir.join("running-1-1.json"), b"{\"vers").unwrap();
        assert_eq!((Marker::take_ended(&dir).len(), names()), (1, 1));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reports_are_offered_with_what_happened() {
        let dir = std::env::temp_dir().join(format!("strata-offer-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for n in ["a.json", "b.json"] {
            std::fs::write(dir.join(n), b"{}").unwrap();
        }
        let run = |reports: &[&str], closed: bool| Ended {
            run: Run { reports: reports.iter().map(|s| s.to_string()).collect(), closed, panicked: !closed, ..Default::default() },
            seen: 0,
        };
        assert_eq!(offer(&dir, Vec::new()), None);
        // a report deleted meanwhile is not offered, nor is one outside the folder
        assert_eq!(offer(&dir, vec![run(&["gone.json", ".."], false)]), None);
        let o = offer(&dir, vec![run(&["..\\a.json", "b.json"], true)]).unwrap();
        assert_eq!((o.reports.clone(), o.crashed), (vec![dir.join("a.json"), dir.join("b.json")], false));
        assert_eq!(o.text(), "Strata ran into an internal error last time. 2 crash reports were saved on this PC; nothing was sent.");
        let o = offer(&dir, vec![run(&["a.json"], false)]).unwrap();
        assert_eq!(o.text(), "Strata did not close properly last time. A crash report was saved on this PC; nothing was sent.");
        // closed, and the marker could not be deleted
        assert_eq!(offer(&dir, vec![run(&[], true)]), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn events_are_lines() {
        assert_eq!(line("é".repeat(MAX_EVENT)), "é".repeat(MAX_EVENT));
        assert_eq!(line("é".repeat(MAX_EVENT + 1)), format!("{}…", "é".repeat(MAX_EVENT)));
    }

    #[test]
    fn a_failed_start_says_why_and_where() {
        let t = start_text("no OpenGL", false, &Ok("C:\\x\\strata-crash.json".into()));
        assert!(t.contains("could not open its window") && t.contains("no OpenGL") && t.contains("graphics driver") && t.ends_with("C:\\x\\strata-crash.json"), "{t}");
        let t = start_text("lost", true, &Err("disk full".into()));
        assert!(t.contains("had to close") && !t.contains("graphics driver") && t.ends_with("disk full"), "{t}");
    }
}
