//! Save Sync for PengVIn. `init` runs before the title's first thread and while PengVIn holds the
//! save folder's lock, so saves brought in there are the ones the title loads.

pub mod rows;
pub mod sync;
pub mod units;

use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use pengvin_mod::{Host, LogLevel, NativeMod, declare_mod};
use sha2::{Digest, Sha256};
use sync::{Engine, Origins, Pulled, Shell, Trouble};

const DEFAULT_REMOTE: &str = "pengvin:PengVIn-Saves";
const LOOK_EVERY: Duration = Duration::from_secs(3);
const RETRY_AFTER: Duration = Duration::from_secs(60);
const TOAST_MS: u32 = 6000;

/// Runs programs through PengVIn, which gives them the network the title does not have.
struct HostShell(Host);

impl Shell for HostShell {
    fn run(&self, script: &str, args: &[&str]) -> io::Result<(i32, String)> {
        // Programs report no exit code of their own, so the script's comes last on its output.
        let script = format!("( {script}\n) 2>&1; echo \"exit:$?\"");
        let mut argv = vec!["sh", "-c", &script, "save-sync"];
        argv.extend(args);
        let started = self.0.programs().start(&argv, None, 0, true)?;
        let (mut output, errors) = (started.output, started.errors);
        drop(errors);
        let mut said = Vec::new();
        output.read_to_end(&mut said)?;
        let said = String::from_utf8_lossy(&said).into_owned();
        let (text, code) = said.rsplit_once("exit:").ok_or_else(|| io::Error::other("the program was stopped"))?;
        Ok((code.trim().parse().map_err(io::Error::other)?, text.to_owned()))
    }
}

#[derive(Default)]
struct Signal {
    stop: Mutex<bool>,
    wake: Condvar,
}

struct Shared {
    host: Host,
    engine: Mutex<Engine>,
    signal: Signal,
    toasts: Mutex<Vec<String>>,
    origins: Arc<Mutex<Option<Origins>>>,
}

struct SaveSync {
    host: Host,
    shared: Option<Arc<Shared>>,
    /// Said once the title draws, when there is no `shared` to say it.
    refused: Mutex<Option<String>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

/// The folder of the saves in use, whatever the settings or profile: PengVIn holds its lock file open.
fn title_folder() -> Option<PathBuf> {
    std::fs::read_dir("/proc/self/fd")
        .ok()?
        .flatten()
        .filter_map(|fd| std::fs::read_link(fd.path()).ok())
        .find(|file| file.file_name().is_some_and(|n| n == "instance.lock"))
        .and_then(|file| file.parent().map(Path::to_owned))
}

/// An id that stays the same on this computer, and is not its machine id, which should stay private.
fn machine() -> io::Result<String> {
    let id = std::fs::read_to_string("/etc/machine-id")?;
    let digest = Sha256::digest(format!("pengvin-save-sync {}", id.trim()));
    Ok(digest.iter().take(6).map(|b| format!("{b:02x}")).collect())
}

fn computer_name() -> String {
    let name = std::fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default();
    let name = name.trim();
    if name.is_empty() { "another computer".into() } else { name.to_owned() }
}

/// The first line of `<mods>/.pengvin/data/save-sync/remote.txt`, if the player wrote one.
fn remote(host: &Host) -> String {
    std::fs::read_to_string(Path::new(host.data_dir()).join("remote.txt"))
        .ok()
        .and_then(|t| t.lines().map(str::trim).find(|l| !l.is_empty()).map(str::to_owned))
        .unwrap_or_else(|| DEFAULT_REMOTE.to_owned())
}

fn describe(pulled: &Pulled) -> Option<String> {
    if !pulled.skipped.is_empty() {
        return Some("Save Sync: another computer is still uploading. Restart the game in a minute for its newest save.".into());
    }
    if pulled.changed == 0 {
        return None;
    }
    let from = pulled.from.as_deref().unwrap_or("the cloud");
    Some(if pulled.conflicts > 0 {
        format!("Save Sync: loaded saves from {from}. This computer had different ones; they are in saves-before-sync.")
    } else {
        format!("Save Sync: loaded saves from {from}")
    })
}

fn explain(why: &Trouble) -> String {
    match why {
        Trouble::NotSetUp(why) => format!("Save Sync is not set up: {why}"),
        Trouble::Unreachable(_) => "Save Sync: no connection. Playing this computer's saves; they sync later.".into(),
        Trouble::Local(_) => "Save Sync could not sync. See .pengvin/logs/save-sync.log in the mods folder.".into(),
    }
}

fn start(host: Host) -> Result<Arc<Shared>, String> {
    let title = title_folder().ok_or("could not find the save folder in use")?;
    let machine = machine().map_err(|e| format!("/etc/machine-id: {e}"))?;
    let remote = remote(&host);
    host.log(LogLevel::Info, &format!("syncing {} with {remote} as {machine}", title.display()));
    let mut engine = Engine::open(&title, &machine, &computer_name(), &remote).map_err(|e| e.to_string())?;
    let stamp = format!("{}", now());
    let began = std::time::Instant::now();
    let toast = match engine.pull(&HostShell(host), now(), &stamp) {
        Ok(pulled) => {
            host.log(LogLevel::Info, &format!("pulled in {} ms: {pulled:?}", began.elapsed().as_millis()));
            describe(&pulled)
        }
        Err(why) => {
            host.log(LogLevel::Warn, &format!("no saves brought in: {why}"));
            Some(explain(&why))
        }
    };
    let origins = Arc::new(Mutex::new(engine.origins()));
    let list = rows::SaveList::new(&title, &computer_name(), origins.clone());
    if let Err(why) = rows::install_in_title(host, list) {
        host.log(LogLevel::Warn, &format!("the save menus do not show computers' names: {why}"));
    }
    Ok(Arc::new(Shared {
        host,
        origins,
        engine: Mutex::new(engine),
        signal: Signal::default(),
        toasts: Mutex::new(toast.into_iter().collect()),
    }))
}

fn work(shared: &Shared) {
    let shell = HostShell(shared.host);
    let (mut retry_at, mut warned, mut tidied) = (std::time::Instant::now(), false, false);
    let mut said = String::new();
    // Holding `stop` while logging keeps the host's table from being used once `shutdown` returns.
    let log = |level, line: &str| {
        let stop = lock(&shared.signal.stop);
        if !*stop {
            shared.host.log(level, line);
        }
    };
    loop {
        {
            let stop = lock(&shared.signal.stop);
            let (stop, _) = shared.signal.wake.wait_timeout_while(stop, LOOK_EVERY, |s| !*s).unwrap_or_else(|e| e.into_inner());
            if *stop {
                return;
            }
        }
        let upload = {
            let mut engine = lock(&shared.engine);
            match engine.watch(now()) {
                Ok(false) => {}
                Ok(true) => *lock(&shared.origins) = engine.origins(),
                // Often a save being written; the next look finds it whole.
                Err(why) => {
                    let why = why.to_string();
                    if why != said {
                        log(LogLevel::Warn, &why);
                        said = why;
                    }
                }
            }
            (engine.waiting() && std::time::Instant::now() >= retry_at).then(|| engine.upload())
        };
        let Some(upload) = upload else { continue };
        match upload.send(&shell) {
            Ok(()) => {
                log(LogLevel::Info, "saves uploaded");
                warned = false;
                if !std::mem::replace(&mut tidied, true) {
                    let tidy = lock(&shared.engine).tidy();
                    if let Err(why) = tidy.and_then(|t| t.map_or(Ok(()), |t| t.run(&shell))) {
                        log(LogLevel::Warn, &format!("old saves stay in the cloud for now: {why}"));
                    }
                }
            }
            Err(why) => {
                log(LogLevel::Warn, &format!("saves not uploaded: {why}"));
                retry_at = std::time::Instant::now() + RETRY_AFTER;
                if !std::mem::replace(&mut warned, true) {
                    lock(&shared.toasts).push("Save Sync: could not upload. Trying again every minute.".into());
                }
            }
        }
    }
}

impl NativeMod for SaveSync {
    fn init(host: Host) -> Result<Self, String> {
        // Refusing to load would hide the reason in a log; the game is fine without a sync.
        let (shared, refused) = match start(host) {
            Ok(shared) => (Some(shared), None),
            Err(why) => {
                host.log(LogLevel::Error, &why);
                (None, Some(format!("Save Sync is off: {why}")))
            }
        };
        if let Some(shared) = shared.clone() {
            std::thread::Builder::new().name("save-sync".into()).spawn(move || work(&shared)).map_err(|e| e.to_string())?;
        }
        Ok(Self { host, shared, refused: Mutex::new(refused) })
    }

    fn tick(&self, _frame: u32, _dt: f64, player_ready: bool) {
        if !player_ready {
            return;
        }
        let toasts = self.shared.as_ref().map_or_else(Vec::new, |s| std::mem::take(&mut *lock(&s.toasts)));
        for toast in lock(&self.refused).take().into_iter().chain(toasts) {
            self.host.toast(&toast, TOAST_MS);
        }
    }

    fn shutdown(&self) {
        let Some(shared) = &self.shared else { return };
        *lock(&shared.signal.stop) = true;
        shared.signal.wake.notify_all();
        // The worker holds the engine only while it reads saves; the title has four seconds to end.
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        let mut engine = loop {
            match shared.engine.try_lock() {
                Ok(engine) => break engine,
                Err(std::sync::TryLockError::Poisoned(e)) => break e.into_inner(),
                Err(_) if std::time::Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
                Err(_) => {
                    self.host.log(LogLevel::Warn, "still busy at exit; the last save uploads at the next start");
                    return;
                }
            }
        };
        if let Err(why) = engine.stage(now()) {
            self.host.log(LogLevel::Warn, &format!("the last save may not be uploaded: {why}"));
        }
        if engine.waiting() {
            match engine.upload().send_after_exit(&HostShell(self.host)) {
                Ok(()) => self.host.log(LogLevel::Info, "uploading the last save in the background"),
                Err(why) => self.host.log(LogLevel::Warn, &format!("the last save uploads at the next start: {why}")),
            }
        }
    }
}

declare_mod!(SaveSync);
