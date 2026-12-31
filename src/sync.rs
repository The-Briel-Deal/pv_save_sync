//! Deciding which save is newest, and moving saves between this computer and the cloud folder.
//!
//! The cloud folder holds `objects/<hash>.tar`, one per saved state, and `heads/<computer>.json`,
//! what each computer has. A computer writes only its own head, after the objects it names, so two
//! computers never overwrite each other's file and a reader never sees half an upload.
//!
//! Each unit carries a version vector (`seen`). If one side has seen everything the other has, it is
//! simply newer. If neither has, both were played apart: the later save wins and the other is kept.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::{fs, io};

use serde::{Deserialize, Serialize};

use crate::units::{self, Content, Place};

const FORMAT: u32 = 1;
const KEPT_BACKUPS: usize = 30;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    /// `None` once deleted.
    pub hash: Option<String>,
    pub modified: i64,
    pub seen: BTreeMap<String, i64>,
    /// The name of the computer that made it. Versions before 0.2 did not say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
}

/// Where each synced save is on this computer, and the name of the computer that made it.
pub type Origins = HashMap<String, (Place, Option<String>)>;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Head {
    pub format: u32,
    /// The computer's name, for messages.
    pub name: String,
    pub units: BTreeMap<String, Record>,
    /// The names of the computers met so far, by id.
    #[serde(default)]
    pub machines: BTreeMap<String, String>,
}

/// Runs a shell script with arguments `$1`...: its exit code and what it printed.
pub trait Shell: Send + Sync {
    fn run(&self, script: &str, args: &[&str]) -> io::Result<(i32, String)>;
}

#[derive(Debug, PartialEq, Eq)]
pub enum Trouble {
    /// No `rclone`, or no remote by that name.
    NotSetUp(String),
    /// Most often: offline.
    Unreachable(String),
    Local(String),
}

impl std::fmt::Display for Trouble {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotSetUp(why) => write!(f, "not set up: {why}"),
            Self::Unreachable(why) => write!(f, "cloud not reached: {why}"),
            Self::Local(why) => write!(f, "on this computer: {why}"),
        }
    }
}

impl From<io::Error> for Trouble {
    fn from(e: io::Error) -> Self {
        Self::Local(e.to_string())
    }
}

/// What a start brought in.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Pulled {
    pub changed: usize,
    /// The computer the newest save came from.
    pub from: Option<String>,
    /// Saves of this computer's that lost to a later one played elsewhere, and are kept.
    pub conflicts: usize,
    pub backup: Option<PathBuf>,
    pub skipped: Vec<String>,
}

fn has_seen(a: &Record, b: &Record) -> bool {
    b.seen.iter().all(|(who, at)| a.seen.get(who).is_some_and(|mine| mine >= at))
}

/// The record that stands of two, the same on every computer that sees both.
pub fn newer(a: &Record, b: &Record) -> Record {
    // An older version drops `by` from the records it passes on.
    let keep_by = |mut stands: Record, other: &Record| {
        if stands.by.is_none() && stands.hash == other.hash {
            stands.by.clone_from(&other.by);
        }
        stands
    };
    if has_seen(a, b) {
        return keep_by(a.clone(), b);
    }
    if has_seen(b, a) {
        return keep_by(b.clone(), a);
    }
    // Played apart. A save beats a deletion, then the later one wins.
    let rank = |r: &Record| (r.hash.is_some(), r.modified, r.hash.clone());
    let mut winner = if rank(a) >= rank(b) { keep_by(a.clone(), b) } else { keep_by(b.clone(), a) };
    for (who, at) in a.seen.iter().chain(&b.seen) {
        let mine = winner.seen.entry(who.clone()).or_insert(*at);
        *mine = (*mine).max(*at);
    }
    winner
}

pub struct Engine {
    /// `<saves>/<title>`; its `saves` folder is what is synced.
    title: PathBuf,
    machine: String,
    remote: String,
    /// `None` until this computer first took what the cloud has: until then nothing is sent, so a
    /// new or emptied save folder can never pass for deleted saves.
    state: Option<Head>,
    name: String,
    seen: Vec<Place>,
    hashes: HashMap<String, (Place, String, i64)>,
    referenced: BTreeSet<String>,
}

impl Engine {
    pub fn open(title: &Path, machine: &str, name: &str, remote: &str) -> Result<Self, Trouble> {
        let mut engine = Self {
            title: title.to_owned(),
            machine: machine.to_owned(),
            remote: remote.trim_end_matches('/').to_owned(),
            state: None,
            name: name.to_owned(),
            seen: Vec::new(),
            hashes: HashMap::new(),
            referenced: BTreeSet::new(),
        };
        match fs::read(engine.state_file()) {
            Ok(bytes) => {
                engine.state = serde_json::from_slice::<Head>(&bytes).ok().filter(|s| s.format == FORMAT);
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        Ok(engine)
    }

    fn root(&self) -> PathBuf {
        self.title.join("saves")
    }
    fn own(&self) -> PathBuf {
        self.title.join("save-sync")
    }
    fn state_file(&self) -> PathBuf {
        self.own().join("state.json")
    }
    fn outbox(&self) -> PathBuf {
        self.own().join("outbox")
    }

    fn save_state(&self) -> io::Result<()> {
        let Some(state) = &self.state else { return Ok(()) };
        let bytes = serde_json::to_vec_pretty(state)?;
        units::write_whole(&self.state_file(), &bytes)
    }

    /// The hash and time of `place`, reading it only if it changed.
    fn hashed(&mut self, place: &Place) -> io::Result<(String, i64)> {
        if let Some((at, hash, modified)) = self.hashes.get(&place.key)
            && at == place
        {
            return Ok((hash.clone(), *modified));
        }
        let content = place.read()?;
        let hash = content.hash();
        self.hashes.insert(place.key.clone(), (place.clone(), hash.clone(), content.modified));
        Ok((hash, content.modified))
    }

    /// Notes what changed here since the last look and puts it in the outbox. Whether anything did.
    pub fn stage(&mut self, now: i64) -> Result<bool, Trouble> {
        let places = units::scan(&self.root())?;
        self.stage_places(&places, now)
    }

    fn stage_places(&mut self, places: &[Place], now: i64) -> Result<bool, Trouble> {
        let Some(mut state) = self.state.clone() else { return Ok(false) };
        let had_saves = state.units.iter().any(|(k, r)| units::is_container(k) && r.hash.is_some());
        if had_saves && !places.iter().any(|p| units::is_container(&p.key)) {
            // Every save at once is a wiped or swapped folder, not a player deleting saves.
            self.state = None;
            let _ = fs::remove_file(self.state_file());
            return Ok(false);
        }
        let mut changed = false;
        let bump = |record: &mut Record, machine: &str| {
            let last = record.seen.get(machine).copied().unwrap_or(0);
            record.seen.insert(machine.to_owned(), now.max(last + 1));
        };
        for place in places {
            let (hash, modified) = self.hashed(place)?;
            let known = state.units.get(&place.key);
            if known.is_some_and(|r| r.hash.as_ref() == Some(&hash)) {
                continue;
            }
            let content = place.read()?;
            if content.hash() != hash {
                return Err(Trouble::Local(format!("{} changed while it was read", place.key)));
            }
            units::write_whole(&self.outbox().join("objects").join(format!("{hash}.tar")), &content.pack()?)?;
            let mut record = Record { hash: Some(hash), modified, seen: known.map(|r| r.seen.clone()).unwrap_or_default(), by: Some(self.name.clone()) };
            bump(&mut record, &self.machine);
            state.units.insert(place.key.clone(), record);
            changed = true;
        }
        for (key, record) in &mut state.units {
            if record.hash.is_some() && !places.iter().any(|p| p.key == *key) {
                record.hash = None;
                record.modified = now;
                bump(record, &self.machine);
                changed = true;
            }
        }
        if changed {
            self.set_state(state)?;
        }
        Ok(changed)
    }

    /// The outbox before the state: a crash in between sends a save twice, never not at all.
    fn set_state(&mut self, state: Head) -> io::Result<()> {
        let head = self.outbox().join("heads").join(format!("{}.json", self.machine));
        units::write_whole(&head, &serde_json::to_vec(&state)?)?;
        self.state = Some(state);
        self.save_state()
    }

    /// `None` while this computer does not sync yet.
    pub fn origins(&self) -> Option<Origins> {
        let state = self.state.as_ref()?;
        let made_by = |r: &Record| {
            // Each entry of `seen` is a time, so the latest is the computer that saved last.
            let last = || r.seen.iter().max_by_key(|(_, at)| **at).and_then(|(who, _)| state.machines.get(who));
            r.by.as_ref().or_else(last).cloned()
        };
        let known = self.hashes.iter().filter_map(|(key, (place, hash, _))| {
            let record = state.units.get(key).filter(|r| r.hash.as_ref() == Some(hash))?;
            Some((key.clone(), (place.clone(), made_by(record))))
        });
        Some(known.collect())
    }

    /// For the running game: stages once two looks in a row agree, so a save is not read half done.
    pub fn watch(&mut self, now: i64) -> Result<bool, Trouble> {
        let places = units::scan(&self.root())?;
        if places != self.seen {
            self.seen = places;
            return Ok(false);
        }
        self.stage_places(&places, now)
    }

    /// Before the title starts: brings in what other computers saved.
    pub fn pull(&mut self, shell: &dyn Shell, now: i64, stamp: &str) -> Result<Pulled, Trouble> {
        self.stage(now)?;
        let inbox = self.own().join("inbox");
        if inbox.exists() {
            fs::remove_dir_all(&inbox)?;
        }
        fs::create_dir_all(inbox.join("heads"))?;
        fs::create_dir_all(inbox.join("objects"))?;

        rclone(shell, FETCH_HEADS, &[&self.remote, path(&inbox)?], true)?;
        let mut heads: Vec<(String, Head)> = Vec::new();
        for entry in fs::read_dir(inbox.join("heads"))? {
            let file = entry?.path();
            let Some(machine) = file.file_name().and_then(|n| n.to_str()?.strip_suffix(".json")) else { continue };
            let head: Head = serde_json::from_slice(&fs::read(&file)?)
                .map_err(|e| Trouble::Unreachable(format!("{}: {e}", file.display())))?;
            if head.format != FORMAT {
                return Err(Trouble::NotSetUp(format!("{} uses another version of Save Sync", head.name)));
            }
            heads.push((machine.to_owned(), head));
        }

        let mut cloud: BTreeMap<String, Record> = BTreeMap::new();
        for (_, head) in &heads {
            for (key, record) in head.units.iter().filter(|(k, _)| units::key_ok(k)) {
                let hash_ok = |h: &String| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit());
                if !record.hash.as_ref().is_none_or(hash_ok) {
                    continue;
                }
                let stands = cloud.get(key).map_or_else(|| record.clone(), |other| newer(other, record));
                cloud.insert(key.clone(), stands);
            }
        }

        let joining = self.state.is_none();
        let before = self.state.clone().unwrap_or_default().units;
        let places = units::scan(&self.root())?;
        let mut here: BTreeMap<String, (Place, String)> = BTreeMap::new();
        for place in &places {
            let (hash, _) = self.hashed(place)?;
            here.insert(place.key.clone(), (place.clone(), hash));
        }

        // What each unit becomes. Joining, the cloud's saves stand and this computer's others are
        // added to them.
        let mut target: BTreeMap<String, Record> = before.clone();
        for (key, theirs) in &cloud {
            if joining && theirs.hash.is_none() && here.contains_key(key) {
                continue;
            }
            let stands = before.get(key).map_or_else(|| theirs.clone(), |ours| newer(ours, theirs));
            target.insert(key.clone(), stands);
        }

        let wanted: Vec<(String, String)> = target
            .iter()
            .filter_map(|(key, r)| Some((key.clone(), r.hash.clone()?)))
            .filter(|(key, hash)| here.get(key).is_none_or(|(_, h)| h != hash))
            .collect();
        if !wanted.is_empty() {
            let names: BTreeSet<String> = wanted.iter().map(|(_, hash)| format!("{hash}.tar\n")).collect();
            fs::write(inbox.join("wanted"), names.into_iter().collect::<String>())?;
            rclone(shell, FETCH_OBJECTS, &[&self.remote, path(&inbox)?], false)?;
        }

        let mut out = Pulled::default();
        let backup = self.title.join("saves-before-sync").join(stamp);
        let mut newest = None;
        let mut machines = self.state.clone().unwrap_or_default().machines;
        machines.extend(heads.iter().map(|(id, head)| (id.clone(), head.name.clone())));
        machines.insert(self.machine.clone(), self.name.clone());
        let mut state = Head { format: FORMAT, name: self.name.clone(), units: before.clone(), machines };
        for (key, record) in target {
            let ours = here.get(&key);
            if record.hash.as_deref() == ours.map(|(_, h)| h.as_str()) {
                state.units.insert(key, record);
                continue;
            }
            let content = match &record.hash {
                None => None,
                Some(hash) => {
                    let whole = fs::read(inbox.join("objects").join(format!("{hash}.tar")))
                        .and_then(|bytes| Content::unpack(&bytes, record.modified))
                        .ok()
                        .filter(|c| c.hash() == *hash);
                    let Some(content) = whole else {
                        // Its upload may still be under way. This computer's stays as it was.
                        out.skipped.push(key);
                        continue;
                    };
                    Some(content)
                }
            };
            if let Some((place, _)) = ours {
                place.read()?.keep(&backup, &key)?;
                out.backup = Some(backup.clone());
                let apart = before.get(&key).is_none_or(|mine| cloud.get(&key).is_some_and(|c| !has_seen(c, mine)));
                out.conflicts += usize::from(apart);
            }
            match content {
                Some(content) => {
                    content.install(&self.root(), &key)?;
                    if units::is_container(&key) && newest.as_ref().is_none_or(|(at, _)| *at < record.modified) {
                        let from = heads.iter().find(|(m, h)| *m != self.machine && h.units.get(&key).is_some_and(|r| r.hash == record.hash));
                        newest = Some((record.modified, from.map(|(_, h)| h.name.clone())));
                    }
                }
                None => units::remove(&self.root(), &key)?,
            }
            out.changed += 1;
            state.units.insert(key, record);
        }
        out.from = newest.and_then(|(_, from)| from);

        self.referenced = heads.iter().flat_map(|(_, h)| h.units.values()).filter_map(|r| r.hash.clone()).collect();
        let resend = heads.iter().find(|(m, _)| *m == self.machine).is_none_or(|(_, h)| h.units != state.units);
        if joining || self.state.as_ref() != Some(&state) || resend {
            self.set_state(state)?;
        }
        self.stage(now)?;
        fs::remove_dir_all(&inbox)?;
        self.prune_backups();
        Ok(out)
    }

    fn prune_backups(&self) {
        let mut all: Vec<PathBuf> = fs::read_dir(self.title.join("saves-before-sync"))
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .collect();
        all.sort();
        for old in all.iter().rev().skip(KEPT_BACKUPS) {
            let _ = fs::remove_dir_all(old);
        }
    }

    pub fn waiting(&self) -> bool {
        self.outbox().join("heads").join(format!("{}.json", self.machine)).exists()
    }

    /// What an upload needs, so that it can run without holding the engine.
    pub fn upload(&self) -> Upload {
        Upload { outbox: self.outbox(), log: self.own().join("last-upload.log"), remote: self.remote.clone(), machine: self.machine.clone() }
    }

    /// The saves no computer has any more, for [`Tidy::run`]. Only right after a pull, whose heads
    /// say what is in use.
    pub fn tidy(&mut self) -> Result<Option<Tidy>, Trouble> {
        let mut used = std::mem::take(&mut self.referenced);
        used.extend(self.state.iter().flat_map(|s| s.units.values()).filter_map(|r| r.hash.clone()));
        if used.is_empty() {
            return Ok(None);
        }
        let list = self.own().join("in-use");
        units::write_whole(&list, used.iter().map(|h| format!("{h}.tar\n")).collect::<String>().as_bytes())?;
        Ok(Some(Tidy { list, remote: self.remote.clone() }))
    }
}

pub struct Tidy {
    list: PathBuf,
    remote: String,
}

impl Tidy {
    /// Deletes saves not in use two weeks after they were made.
    pub fn run(&self, shell: &dyn Shell) -> Result<(), Trouble> {
        rclone(shell, TIDY, &[&self.remote, path(&self.list)?], true)
    }
}

pub struct Upload {
    outbox: PathBuf,
    log: PathBuf,
    remote: String,
    machine: String,
}

impl Upload {
    /// Sends the outbox and empties it of what was sent.
    pub fn send(&self, shell: &dyn Shell) -> Result<(), Trouble> {
        let head = self.outbox.join("heads").join(format!("{}.json", self.machine));
        fs::create_dir_all(self.outbox.join("objects"))?;
        // Fixed before the objects are sent, so the head sent never names one that was not.
        let sent_head = fs::read(&head)?;
        let objects: Vec<PathBuf> = fs::read_dir(self.outbox.join("objects"))?.flatten().map(|e| e.path()).collect();
        let sending = self.outbox.join("sending").join(format!("{}.json", self.machine));
        units::write_whole(&sending, &sent_head)?;
        rclone(shell, SEND, &[&self.remote, path(&self.outbox)?, "sending"], false)?;
        for object in objects {
            let _ = fs::remove_file(object);
        }
        if fs::read(&head).is_ok_and(|now| now == sent_head) {
            let _ = fs::remove_file(&head);
        }
        Ok(())
    }

    /// Starts sending in the background and returns: it goes on after the title has ended. The
    /// outbox stays, so the next start sends again whatever did not arrive.
    pub fn send_after_exit(&self, shell: &dyn Shell) -> Result<(), Trouble> {
        fs::create_dir_all(self.outbox.join("objects"))?;
        let script = format!("setsid -f sh -c '{SEND}' sh \"$1\" \"$2\" heads >\"$3\" 2>&1 </dev/null");
        rclone(shell, &script, &[&self.remote, path(&self.outbox)?, path(&self.log)?], false)
    }
}

const FETCH_HEADS: &str = r#"timeout 25 rclone copy "$1/heads" "$2/heads" --ignore-times --contimeout 6s --timeout 15s --retries 1 --low-level-retries 2"#;
const FETCH_OBJECTS: &str = r#"timeout 90 rclone copy "$1/objects" "$2/objects" --files-from-raw "$2/wanted" --contimeout 6s --timeout 20s --retries 2"#;
// No single quotes in this one: `send_after_exit` puts it in a pair.
const SEND: &str = r#"timeout 300 rclone copy "$2/objects" "$1/objects" --exclude "*.tmp" && timeout 60 rclone copy "$2/$3" "$1/heads" --ignore-times --exclude "*.tmp""#;
const TIDY: &str = r#"timeout 120 rclone delete "$1/objects" --min-age 14d --exclude-from "$2""#;

/// rclone's exit code for a folder that is not there.
const NO_FOLDER: i32 = 3;

fn path(p: &Path) -> Result<&str, Trouble> {
    p.to_str().ok_or_else(|| Trouble::Local(format!("{} is not UTF-8", p.display())))
}

fn rclone(shell: &dyn Shell, script: &str, args: &[&str], may_be_missing: bool) -> Result<(), Trouble> {
    let script = format!("unset LD_PRELOAD LD_LIBRARY_PATH; PATH=\"$HOME/.local/bin:$HOME/bin:$PATH\"; command -v rclone >/dev/null || exit 127\n{script}");
    let (code, said) = shell.run(&script, args).map_err(|e| Trouble::Local(format!("could not start a program: {e}")))?;
    let last = said.trim().lines().last().unwrap_or("").trim().to_owned();
    match code {
        0 => Ok(()),
        NO_FOLDER if may_be_missing => Ok(()),
        127 => Err(Trouble::NotSetUp("rclone is not installed; run setup.sh".into())),
        _ if said.contains("didn't find section in config file") => {
            Err(Trouble::NotSetUp("no cloud account yet; run setup.sh".into()))
        }
        124 => Err(Trouble::Unreachable("it took too long".into())),
        _ => Err(Trouble::Unreachable(format!("rclone ended with {code}: {last}"))),
    }
}
