//! One Strata per user and logon session. A start hands the places it was
//! asked to scan to the instance that runs, over a named pipe, and exits; with
//! none running it becomes the instance, elevated when it may be. A mutex held
//! from before the look for an instance until one listens keeps starts that
//! come together (several folders selected in Explorer) from each becoming
//! one, and from each asking for administrator rights.

use crate::state::Settings;
use crossbeam_channel::Receiver;
use std::sync::{Arc, OnceLock};
use strata_core::launch::{Item, Request};

/// What `main` does after `start`.
pub enum Started {
    /// The places went to the instance that runs, or to an elevated copy of this start.
    Exit,
    /// Run the app: as the instance, or on its own where there cannot be one.
    Run(Option<Instance>),
}

/// The listening side, held by the app.
pub struct Instance {
    rx: Receiver<Request>,
    /// Wakes the app when a start has handed something over.
    waker: Arc<OnceLock<egui::Context>>,
    #[cfg(windows)]
    inner: win::Inner,
}

impl Instance {
    pub fn attach(&self, ctx: &egui::Context) {
        let _ = self.waker.set(ctx.clone());
    }

    /// What starts handed over since the last call.
    pub fn take(&self) -> Vec<Request> {
        self.rx.try_iter().collect()
    }

    /// The instance runs under another account than the user it is for
    /// (elevated with an administrator's password): its HKEY_CURRENT_USER is
    /// not the user's.
    pub fn other_account(&self) -> bool {
        #[cfg(windows)]
        {
            !self.inner.id.sid.eq_ignore_ascii_case(&self.inner.id.own)
        }
        #[cfg(not(windows))]
        {
            false
        }
    }

    /// Hands over to an elevated copy started with `args`. Starts that come
    /// meanwhile wait and reach the copy. False if elevation was refused:
    /// this instance then listens again.
    pub fn restart_elevated(&mut self, args: &[String]) -> bool {
        #[cfg(windows)]
        {
            self.inner.restart_elevated(args, &self.waker)
        }
        #[cfg(not(windows))]
        {
            let _ = args;
            false
        }
    }
}

/// The place an item names as this process can reach it: the letter of a
/// mapped network drive is unknown to an elevated process, the share is not.
pub fn place(i: &Item) -> String {
    match &i.unc {
        Some(unc) if !std::path::Path::new(&i.path).exists() => unc.clone(),
        _ => i.path.clone(),
    }
}

/// The places named on the command line (`args` repaired, flags among them).
pub fn items(args: &[String]) -> Vec<Item> {
    args.iter()
        .filter(|a| !strata_core::launch::is_flag(a))
        .map(|a| {
            let path = crate::platform::absolute(a);
            let unc = crate::platform::share_path(&path);
            Item { path, unc }
        })
        .collect()
}

/// Decides what this start is: a messenger for the instance that runs, the
/// parent of an elevated instance, or the instance.
pub fn start(args: &[String], items: &[Item], settings: &mut Settings) -> Started {
    #[cfg(windows)]
    {
        win::start(args, items, settings)
    }
    #[cfg(not(windows))]
    {
        let _ = (args, items, settings);
        Started::Run(None)
    }
}

#[cfg(windows)]
mod win {
    use super::{Instance, Started};
    use crate::platform::{self, Child};
    use crate::state::Settings;
    use crossbeam_channel::Sender;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, OnceLock};
    use std::time::{Duration, Instant};
    use strata_core::launch::{self, Item, Reply, Request};
    use windows::core::HSTRING;
    use windows::Win32::Foundation::{
        CloseHandle, GetLastError, LocalFree, ERROR_FILE_NOT_FOUND, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, HANDLE, HLOCAL, WAIT_ABANDONED, WAIT_OBJECT_0,
    };
    use windows::Win32::Security::Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
    use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
    use windows::Win32::Storage::FileSystem::{ReadFile, WriteFile, FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX, SECURITY_IDENTIFICATION};
    use windows::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, GetNamedPipeServerProcessId, PeekNamedPipe, WaitNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
        PIPE_TYPE_BYTE, PIPE_WAIT,
    };
    use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
    use windows::Win32::System::Threading::{CreateMutexW, GetCurrentProcessId, ReleaseMutex, WaitForSingleObject};
    use windows::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow;

    /// A start waits this long for another one's turn (its elevation prompt included).
    const LOCK_WAIT_MS: u32 = 180_000;
    /// An elevated copy listens within this, or it never will.
    const LISTEN_WAIT: Duration = Duration::from_secs(20);
    /// The instance answers within this, or it is taken for hung.
    const ANSWER_WAIT: Duration = Duration::from_secs(5);
    /// A start that connected sends its line within this.
    const LINE_WAIT: Duration = Duration::from_secs(3);

    #[derive(Clone)]
    pub struct Identity {
        /// The user the instance is for: the one whose click started it.
        pub sid: String,
        /// The account this process runs as.
        pub own: String,
        pub session: u32,
    }

    impl Identity {
        fn pipe(&self) -> String {
            launch::pipe_name(&self.sid, self.session)
        }
    }

    fn identity(args: &[String], handed: bool) -> Option<Identity> {
        let own = platform::user_sid().filter(|s| launch::valid_sid(s))?;
        // only a start made by Strata is told whose instance it is
        let sid = launch::flag_value(args, "--for").filter(|s| handed && launch::valid_sid(s)).map(str::to_string).unwrap_or_else(|| own.clone());
        let mut session = 0u32;
        unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut session) }.ok()?;
        Some(Identity { sid, own, session })
    }

    pub fn start(args: &[String], items: &[Item], settings: &mut Settings) -> Started {
        let has = |f: &str| args.iter().any(|a| a == f);
        let handed = has("--elevated") || has("--takeover");
        let id = identity(args, handed);
        let req = Request::new(items.to_vec());
        if handed {
            // started by a start that holds the mutex, or by the instance it replaces
            let Some(id) = id else {
                return Started::Run(None);
            };
            let pipe = id.pipe();
            return match listen(id) {
                Some(i) => Started::Run(Some(i)),
                // someone listens already: the places are theirs
                None if forward(&pipe, &req) == Forward::Done => Started::Exit,
                None => Started::Run(None),
            };
        }
        let lock = id.as_ref().and_then(Lock::acquire);
        // without a name to listen on, or with an instance that does not answer:
        // a window of its own rather than none
        let mut alone = id.is_none();
        if let Some(id) = &id {
            match forward(&id.pipe(), &req) {
                Forward::Done => return Started::Exit,
                Forward::NoInstance => {}
                Forward::Unreachable => alone = true,
            }
        }
        if launch::should_elevate(platform::is_elevated(), has("--no-elevate"), !items.is_empty(), settings.ask_admin, settings.admin_declined) {
            let mut a: Vec<String> = args.iter().filter(|a| launch::is_flag(a) && !a.starts_with("--for=")).cloned().collect();
            // the elevated copy does not have this user's mapped drive letters
            a.extend(items.iter().map(|i| i.unc.clone().unwrap_or_else(|| i.path.clone())));
            a.push("--elevated".into());
            if let Some(id) = &id {
                a.push(format!("--for={}", id.sid));
            }
            match platform::relaunch_elevated(&a) {
                Some(child) => {
                    if let Some(id) = &id {
                        wait_listening(&id.pipe(), &child);
                    }
                    return Started::Exit;
                }
                // refused: a plain start does not ask again, the status bar offers it
                None if items.is_empty() => {
                    settings.admin_declined = true;
                    settings.save();
                }
                None => {}
            }
        }
        let inst = if alone { None } else { id.and_then(listen) };
        drop(lock);
        Started::Run(inst)
    }

    // -----------------------------------------------------------------------
    // The start's side

    #[derive(PartialEq, Eq, Debug)]
    enum Forward {
        Done,
        NoInstance,
        Unreachable,
    }

    fn forward(pipe: &str, req: &Request) -> Forward {
        let until = Instant::now() + ANSWER_WAIT;
        let file = loop {
            // the other end may learn who connects, not act as them
            match std::fs::OpenOptions::new().read(true).write(true).security_qos_flags(SECURITY_IDENTIFICATION.0).open(pipe) {
                Ok(f) => break f,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Forward::NoInstance,
                // it is answering another start
                Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY.0 as i32) && Instant::now() < until => unsafe {
                    let _ = WaitNamedPipeW(&HSTRING::from(pipe), 250);
                },
                Err(_) => return Forward::Unreachable,
            }
        };
        // this start came from the user's click, so it may pass the foreground on
        let mut pid = 0u32;
        if unsafe { GetNamedPipeServerProcessId(HANDLE(file.as_raw_handle()), &mut pid) }.is_ok() {
            let _ = unsafe { AllowSetForegroundWindow(pid) };
        }
        let line = req.line();
        let (tx, rx) = crossbeam_channel::bounded(1);
        std::thread::spawn(move || {
            let _ = tx.send(exchange(file, &line));
        });
        match rx.recv_timeout(ANSWER_WAIT) {
            Ok(Some(r)) if r.ok => Forward::Done,
            _ => Forward::Unreachable,
        }
    }

    fn exchange(mut file: std::fs::File, line: &[u8]) -> Option<Reply> {
        use std::io::{Read, Write};
        file.write_all(line).ok()?;
        let mut got = Vec::new();
        let mut buf = [0u8; 512];
        while !got.contains(&b'\n') && got.len() < launch::MAX_MESSAGE {
            match file.read(&mut buf) {
                Ok(n) if n > 0 => got.extend_from_slice(&buf[..n]),
                _ => break,
            }
        }
        let end = got.iter().position(|&b| b == b'\n')?;
        Reply::parse(&got[..end])
    }

    /// Returns once an instance listens on `pipe`, or `child` (which was to
    /// become it) is gone.
    fn wait_listening(pipe: &str, child: &Child) {
        let name = HSTRING::from(pipe);
        let until = Instant::now() + LISTEN_WAIT;
        while Instant::now() < until {
            // returns at once when there is no such pipe
            if unsafe { WaitNamedPipeW(&name, 1) }.as_bool() || unsafe { GetLastError() } != ERROR_FILE_NOT_FOUND {
                return;
            }
            if child.exited_within(40) {
                return;
            }
        }
    }

    /// The mutex of starts, held by the thread that acquired it.
    struct Lock {
        h: HANDLE,
        held: bool,
    }

    impl Lock {
        fn acquire(id: &Identity) -> Option<Lock> {
            let name = HSTRING::from(launch::mutex_name(&id.sid));
            let h = Access::forms(id).iter().find_map(|a| unsafe { CreateMutexW(a.attrs(), false, &name) }.ok())?;
            // abandoned: the start that held it died, which frees it
            let r = unsafe { WaitForSingleObject(h, LOCK_WAIT_MS) };
            Some(Lock { h, held: r == WAIT_OBJECT_0 || r == WAIT_ABANDONED })
        }
    }

    impl Drop for Lock {
        fn drop(&mut self) {
            unsafe {
                if self.held {
                    let _ = ReleaseMutex(self.h);
                }
                let _ = CloseHandle(self.h);
            }
        }
    }

    /// Security attributes that let the user's starts in, whatever rights
    /// the instance runs with.
    struct Access {
        sd: PSECURITY_DESCRIPTOR,
        attrs: SECURITY_ATTRIBUTES,
    }

    impl Access {
        fn new(id: &Identity, label: bool) -> Option<Access> {
            let sddl = launch::access_sddl(&[&id.sid, &id.own], label);
            let mut sd = PSECURITY_DESCRIPTOR::default();
            unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(&HSTRING::from(sddl), SDDL_REVISION_1, &mut sd, None) }.ok()?;
            let attrs = SECURITY_ATTRIBUTES { nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: sd.0, bInheritHandle: false.into() };
            Some(Access { sd, attrs })
        }

        /// The access to create with, best first: with the integrity label,
        /// without it, and the system's default where neither is taken. An
        /// instance that only some starts reach is better than none.
        fn forms(id: &Identity) -> Vec<Option<Access>> {
            vec![Access::new(id, true), Access::new(id, false), None]
        }
    }

    trait Attrs {
        fn attrs(&self) -> Option<*const SECURITY_ATTRIBUTES>;
    }

    impl Attrs for Option<Access> {
        fn attrs(&self) -> Option<*const SECURITY_ATTRIBUTES> {
            self.as_ref().map(|a| &a.attrs as *const _)
        }
    }

    impl Drop for Access {
        fn drop(&mut self) {
            unsafe {
                let _ = LocalFree(Some(HLOCAL(self.sd.0)));
            }
        }
    }

    // -----------------------------------------------------------------------
    // The instance's side

    pub struct Inner {
        pub id: Identity,
        tx: Sender<Request>,
        server: Option<Server>,
    }

    struct Server {
        stop: Arc<AtomicBool>,
        thread: std::thread::JoinHandle<()>,
    }

    struct Pipe(HANDLE);
    // the handle is used by the serving thread alone
    unsafe impl Send for Pipe {}

    impl Drop for Pipe {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }

    /// Becomes the instance. None if one listens already.
    fn listen(id: Identity) -> Option<Instance> {
        let (tx, rx) = crossbeam_channel::unbounded();
        let waker = Arc::new(OnceLock::new());
        let server = Server::start(&id, tx.clone(), waker.clone())?;
        Some(Instance { rx, waker, inner: Inner { id, tx, server: Some(server) } })
    }

    impl Server {
        fn start(id: &Identity, tx: Sender<Request>, waker: Arc<OnceLock<egui::Context>>) -> Option<Server> {
            let name = HSTRING::from(id.pipe());
            // one pipe, one connection at a time: starts take turns through the
            // mutex, and nobody else can add a listener under this name
            let create = |a: &Option<Access>| {
                let h = unsafe {
                    CreateNamedPipeW(
                        &name,
                        PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
                        PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                        1,
                        4096,
                        64 << 10,
                        0,
                        a.attrs(),
                    )
                };
                (!h.is_invalid()).then_some(Pipe(h))
            };
            let pipe = Access::forms(id).iter().find_map(create)?;
            let stop = Arc::new(AtomicBool::new(false));
            let s2 = stop.clone();
            let thread = std::thread::Builder::new().name("instance".into()).spawn(move || serve(pipe, s2, tx, waker)).ok()?;
            Some(Server { stop, thread })
        }
    }

    fn serve(pipe: Pipe, stop: Arc<AtomicBool>, tx: Sender<Request>, waker: Arc<OnceLock<egui::Context>>) {
        loop {
            // a start that connected before this call counts as connected
            let connected = match unsafe { ConnectNamedPipe(pipe.0, None) } {
                Ok(()) => true,
                Err(e) => e.code() == ERROR_PIPE_CONNECTED.to_hresult(),
            };
            if stop.load(Ordering::Relaxed) {
                return;
            }
            if !connected {
                std::thread::sleep(Duration::from_millis(50));
                continue;
            }
            if let Some(req) = read_line(&pipe).and_then(|l| Request::parse(&l)) {
                let reply = Reply { ok: tx.send(req).is_ok(), pid: std::process::id() };
                if let Some(ctx) = waker.get() {
                    ctx.request_repaint();
                }
                let mut n = 0u32;
                if unsafe { WriteFile(pipe.0, Some(&reply.line()), Some(&mut n), None) }.is_ok() {
                    // disconnecting drops what the start has not read yet
                    wait_closed(&pipe);
                }
            }
            unsafe {
                let _ = DisconnectNamedPipe(pipe.0);
            }
        }
    }

    /// Bytes waiting in the pipe; None once the other end is gone.
    fn waiting(pipe: &Pipe) -> Option<u32> {
        let mut n = 0u32;
        unsafe { PeekNamedPipe(pipe.0, None, 0, None, Some(&mut n), None) }.ok().map(|()| n)
    }

    /// One line from a start, without waiting on one that sends none.
    fn read_line(pipe: &Pipe) -> Option<Vec<u8>> {
        let until = Instant::now() + LINE_WAIT;
        let mut line = Vec::new();
        loop {
            let n = waiting(pipe)?;
            if n == 0 {
                if Instant::now() > until {
                    return None;
                }
                std::thread::sleep(Duration::from_millis(2));
                continue;
            }
            let mut buf = vec![0u8; (n as usize).min(64 << 10)];
            let mut got = 0u32;
            unsafe { ReadFile(pipe.0, Some(&mut buf), Some(&mut got), None) }.ok()?;
            line.extend_from_slice(&buf[..got as usize]);
            if let Some(end) = line.iter().position(|&b| b == b'\n') {
                line.truncate(end);
                return Some(line);
            }
            if line.len() > launch::MAX_MESSAGE {
                return None;
            }
        }
    }

    fn wait_closed(pipe: &Pipe) {
        let until = Instant::now() + LINE_WAIT;
        while waiting(pipe).is_some() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    impl Inner {
        /// Stops listening, so that the name is free for the copy that takes over.
        fn stop(&mut self) {
            let Some(s) = self.server.take() else {
                return;
            };
            s.stop.store(true, Ordering::Relaxed);
            let pipe = self.id.pipe();
            let until = Instant::now() + LINE_WAIT;
            while !s.thread.is_finished() && Instant::now() < until {
                // a connection ends its wait for one
                drop(std::fs::OpenOptions::new().read(true).write(true).open(&pipe));
                std::thread::sleep(Duration::from_millis(10));
            }
            if s.thread.is_finished() {
                let _ = s.thread.join();
            }
        }

        pub fn restart_elevated(&mut self, args: &[String], waker: &Arc<OnceLock<egui::Context>>) -> bool {
            // starts that come now wait, and find the copy
            let lock = Lock::acquire(&self.id);
            self.stop();
            let mut a = args.to_vec();
            a.push("--takeover".into());
            a.push(format!("--for={}", self.id.sid));
            let launched = match platform::relaunch_elevated(&a) {
                Some(child) => {
                    wait_listening(&self.id.pipe(), &child);
                    true
                }
                None => {
                    self.server = Server::start(&self.id, self.tx.clone(), waker.clone());
                    false
                }
            };
            drop(lock);
            launched
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// An identity no running Strata listens under, one per test.
        fn id(n: u32) -> Identity {
            let own = platform::user_sid().expect("the user's SID");
            Identity { sid: own.clone(), own, session: 0x8000_0000 | ((std::process::id() & 0xF_FFFF) << 8) | n }
        }

        fn places() -> Request {
            Request::new(vec![Item { path: "C:\\".into(), unc: None }, Item { path: "Z:\\Films".into(), unc: Some("\\\\nas\\media\\Films".into()) }])
        }

        /// Connects like a start does, waiting while the instance answers another.
        fn connect(pipe: &str) -> std::fs::File {
            loop {
                match std::fs::OpenOptions::new().read(true).write(true).open(pipe) {
                    Ok(f) => return f,
                    Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY.0 as i32) => std::thread::sleep(Duration::from_millis(5)),
                    Err(e) => panic!("{e}"),
                }
            }
        }

        #[test]
        fn a_start_hands_its_places_to_the_instance() {
            let id = id(1);
            let pipe = id.pipe();
            assert_eq!(forward(&pipe, &places()), Forward::NoInstance);
            let inst = listen(id.clone()).expect("the first listens");
            assert!(listen(id).is_none(), "one instance per name");
            assert_eq!(forward(&pipe, &places()), Forward::Done);
            // a plain start: nothing to scan, the window comes to the front
            assert_eq!(forward(&pipe, &Request::new(Vec::new())), Forward::Done);
            assert_eq!(inst.take(), vec![places(), Request::new(Vec::new())]);
            assert!(inst.take().is_empty());
            assert!(!inst.other_account());
        }

        #[test]
        fn handing_over_frees_the_name_and_a_refusal_takes_it_back() {
            let id = id(2);
            let pipe = id.pipe();
            let mut inst = listen(id.clone()).expect("listens");
            inst.inner.stop();
            assert_eq!(forward(&pipe, &places()), Forward::NoInstance);
            // the copy that takes over can listen now
            let mut copy = listen(id).expect("the name is free");
            assert_eq!(forward(&pipe, &places()), Forward::Done);
            assert_eq!((inst.take().len(), copy.take().len()), (0, 1));
            // elevation refused: no copy, the instance listens again
            copy.inner.stop();
            inst.inner.server = Server::start(&inst.inner.id, inst.inner.tx.clone(), inst.waker.clone());
            assert!(inst.inner.server.is_some());
            assert_eq!(forward(&pipe, &places()), Forward::Done);
            assert_eq!(inst.take(), vec![places()]);
        }

        #[test]
        fn a_start_that_sends_nothing_does_not_hold_up_the_next() {
            let id = id(3);
            let pipe = id.pipe();
            let inst = listen(id).expect("listens");
            let silent = connect(&pipe);
            let t0 = Instant::now();
            assert_eq!(forward(&pipe, &places()), Forward::Done);
            assert!(t0.elapsed() < ANSWER_WAIT);
            drop(silent);
            // nor does one that sends something else
            use std::io::Write;
            let mut odd = connect(&pipe);
            odd.write_all(b"hello\n").unwrap();
            assert_eq!(forward(&pipe, &Request::new(Vec::new())), Forward::Done);
            assert_eq!(inst.take(), vec![places(), Request::new(Vec::new())]);
        }

        #[test]
        fn starts_take_turns() {
            // a name of its own, so a Strata that is starting does not join in
            let mut id = id(4);
            id.sid = format!("S-1-5-21-1-2-3-{}", std::process::id());
            let first = Lock::acquire(&id).expect("a mutex");
            assert!(first.held);
            let second = std::thread::spawn(move || {
                let t0 = Instant::now();
                let l = Lock::acquire(&id).expect("a mutex");
                (l.held, t0.elapsed())
            });
            std::thread::sleep(Duration::from_millis(300));
            drop(first);
            let (held, waited) = second.join().unwrap();
            assert!(held && waited >= Duration::from_millis(250), "{held} {waited:?}");
        }
    }
}
