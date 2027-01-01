// SPDX-License-Identifier: GPL-3.0-or-later
//
// Adapted in December 2026 from PengVIn's `pengvin_menu/save_names.rs` and `pengvin_menu/hook.rs`,
// copyright the PengVIn contributors, GPL-3.0-or-later.

//! The computer each save was made on, shown on the rows of the title's Save and Load menus.
//!
//! The title draws every menu text with one function. A save's row is three of them: its label with
//! the progress ("Gone Fishing (3%)"), the date ("11/25/26") and the time ("22:40"). PengVIn hooks
//! that function too, to show the player's own names for saves. This hook runs in front of it: it
//! lets each text through, then puts "<label> - <computer>" on the label of a row it knows. That
//! text no longer ends in a progress, so PengVIn does not take it for a label.

use std::collections::HashMap;
use std::ffi::CString;
use std::fs;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use pengvin_mod::Host;
use pengvin_mod::detours::{DetourDesc, HOOK_OK};

use crate::lock;
use crate::sync::Origins;
use crate::units::{self, Place};

/// The title's `fwuiText::ApplyText`, and the bytes it starts with, as PengVIn's own hook has them.
const APPLY_TEXT: usize = 0x1f6_9aa0;
const APPLY_TEXT_BYTES: [u8; 8] = [0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x28];
/// From a text's node to its parent, and to the text's display.
const PARENT: usize = 0x70;
const DISPLAY: usize = 0xc8;
const HEADER: &[u8] = b"Save Game Header";
const MOST_ROWS: usize = 512;

type ApplyText = extern "win64" fn(node: usize, display: usize, text: usize, dirty: u32);
type Read = Box<dyn Fn(usize, &mut [u8]) -> bool + Send + Sync>;

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Label,
    Date,
    Time,
}

fn kind(s: &str) -> Option<Kind> {
    let b = s.as_bytes();
    let digits = |at: &[usize]| at.iter().all(|&i| b.get(i).is_some_and(u8::is_ascii_digit));
    if s.ends_with("%)") && s.contains(" (") {
        Some(Kind::Label)
    } else if b.len() == 8 && b[2] == b'/' && b[5] == b'/' && digits(&[0, 1, 3, 4, 6, 7]) {
        Some(Kind::Date)
    } else if b.len() == 5 && b[2] == b':' && digits(&[0, 1, 3, 4]) {
        Some(Kind::Time)
    } else {
        None
    }
}

/// A story save as its row shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Shown {
    label: String,
    date: String,
    hour: u32,
    minute: u32,
    /// The player's name for it.
    name: Option<String>,
    host: String,
}

fn local(saved: i64) -> Option<(String, u32, u32)> {
    let t = saved as libc::time_t;
    // SAFETY: all zeroes is a valid `tm`, and both pointers are to locals.
    let tm = unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&t, &mut tm).is_null() {
            return None;
        }
        tm
    };
    let date = format!("{:02}/{:02}/{:02}", tm.tm_mon + 1, tm.tm_mday, tm.tm_year % 100);
    Some((date, tm.tm_hour as u32, tm.tm_min as u32))
}

/// A save header's label (UTF-16, NUL-padded) and save time.
fn header(bytes: &[u8]) -> Option<(String, i64)> {
    let saved = i64::from_le_bytes(bytes.get(0x10..0x18)?.try_into().ok()?);
    let units: Vec<u16> =
        bytes.get(0x24..0x128)?.as_chunks::<2>().0.iter().map(|&c| u16::from_le_bytes(c)).take_while(|&u| u != 0).collect();
    Some((String::from_utf16_lossy(&units), saved))
}

/// The story saves on this computer with the computer each was made on, read again as they change.
pub struct SaveList {
    root: PathBuf,
    /// This computer: a save not synced yet was made here.
    own: String,
    origins: Arc<Mutex<Option<Origins>>>,
    read: Mutex<(Option<Instant>, Vec<Shown>)>,
}

impl SaveList {
    pub fn new(title: &Path, own: &str, origins: Arc<Mutex<Option<Origins>>>) -> Self {
        Self { root: title.join("saves"), own: own.to_owned(), origins, read: Mutex::new((None, Vec::new())) }
    }

    fn shown(&self, place: &Place, origins: &Origins) -> Option<Shown> {
        let (folder, container) = place.key.rsplit_once('/')?;
        let slot = container.split('~').next().filter(|s| s.starts_with("SARC"))?;
        let manifest = fs::read(place.path.join(units::MANIFEST)).ok()?;
        let at = units::blob_names(&manifest)?.iter().position(|n| *n == HEADER)?;
        let (label, saved) = header(&fs::read(place.path.join(at.to_string())).ok()?)?;
        let (date, hour, minute) = local(saved)?;
        // The first page of the main playthrough keeps its names beside its folder, not in it.
        let names = if folder.contains(".playthroughs") { folder.to_owned() } else { format!("{folder}.playthroughs") };
        let names = fs::read_to_string(self.root.join(names).join("names")).unwrap_or_default();
        let name = names.lines().filter_map(|l| l.split_once('\t')).find(|(s, n)| *s == slot && !n.trim().is_empty());
        let host = match origins.get(&place.key) {
            Some((synced, by)) if synced == place => by.clone()?,
            _ => self.own.clone(),
        };
        Some(Shown { label, date, hour, minute, name: name.map(|(_, n)| n.trim().to_owned()), host })
    }

    fn list(&self) -> Vec<Shown> {
        let origins = lock(&self.origins);
        let Some(origins) = origins.as_ref() else { return Vec::new() };
        units::scan(&self.root).unwrap_or_default().iter().filter_map(|p| self.shown(p, origins)).collect()
    }

    /// The text for the row showing `label`, `date` and `time`.
    pub fn text(&self, label: &str, date: &str, time: &str) -> Option<String> {
        let mut read = lock(&self.read);
        // A save just made is not in the list yet, so a row not found is looked for again sooner.
        for wait in [Duration::from_secs(1), Duration::from_millis(200)] {
            if read.0.is_none_or(|at| at.elapsed() > wait) {
                *read = (Some(Instant::now()), self.list());
            }
            if let Some(text) = find(&read.1, label, date, time) {
                return Some(text);
            }
        }
        None
    }
}

fn find(saves: &[Shown], label: &str, date: &str, time: &str) -> Option<String> {
    let (base, progress) = label.rsplit_once(" (")?;
    let hour: u32 = time.get(..2)?.parse().ok()?;
    let minute: u32 = time.get(3..)?.parse().ok()?;
    // The title may show the hour on a 12-hour clock.
    let mut same = saves.iter().filter(|s| s.label == base && s.date == date && s.minute == minute && s.hour % 12 == hour % 12);
    let save = same.next()?;
    if same.any(|other| (&other.host, &other.name) != (&save.host, &save.name)) {
        // Two saves whose rows look the same: better no computer than the wrong one.
        return None;
    }
    Some(format!("{} ({progress} - {}", save.name.as_ref().unwrap_or(&save.label), save.host))
}

#[derive(Default)]
struct Row {
    /// The label's node, the node's own type, `dirty`, and the text.
    label: Option<(usize, usize, u32, String)>,
    date: Option<String>,
    time: Option<String>,
}

struct Rows {
    read: Read,
    saves: SaveList,
    rows: Mutex<HashMap<usize, Row>>,
    /// The title keeps the pointer it is given, so each text stays, once.
    texts: Mutex<HashMap<String, CString>>,
}

impl Rows {
    fn read64(&self, at: usize) -> Option<usize> {
        let mut out = [0; 8];
        (at >= 0x1_0000 && (self.read)(at, &mut out)).then(|| usize::from_le_bytes(out)).filter(|&v| v >= 0x1_0000)
    }

    fn string(&self, at: usize) -> Option<String> {
        let mut out = [0; 160];
        // A text may end just before memory that cannot be read.
        let read = at >= 0x1_0000 && ((self.read)(at, &mut out) || (self.read)(at, &mut out[..96]) || (self.read)(at, &mut out[..16]));
        let end = out.iter().position(|&b| b == 0)?;
        read.then(|| std::str::from_utf8(&out[..end]).ok().map(str::to_owned))?
    }

    fn row_of(&self, node: usize) -> Option<usize> {
        self.read64(self.read64(node + PARENT)? + PARENT)
    }

    /// Notes a text about to be drawn. The label to draw again after it, once its row is known.
    fn on_text(&self, node: usize, display: usize, text: usize, dirty: u32) -> Option<(usize, usize, u32)> {
        let text = self.string(text)?;
        let kind = kind(&text)?;
        let row_node = self.row_of(node)?;
        let (label_node, node_type, label_dirty, label, date, time) = {
            let mut rows = lock(&self.rows);
            if rows.len() >= MOST_ROWS && !rows.contains_key(&row_node) {
                rows.clear();
            }
            let row = rows.entry(row_node).or_default();
            match kind {
                Kind::Label if display == node + DISPLAY => row.label = Some((node, self.read64(node)?, dirty, text)),
                Kind::Label => return None,
                Kind::Date => row.date = Some(text),
                Kind::Time => row.time = Some(text),
            }
            let (node, node_type, dirty, label) = row.label.clone()?;
            (node, node_type, dirty, label, row.date.clone()?, row.time.clone()?)
        };
        // Rows go when a menu closes: draw on the label only if it is still this row's.
        if self.read64(label_node) != Some(node_type) || self.row_of(label_node) != Some(row_node) {
            lock(&self.rows).remove(&row_node);
            return None;
        }
        let shown = self.saves.text(&label, &date, &time)?;
        let mut texts = lock(&self.texts);
        let kept = texts.entry(shown.clone()).or_insert_with(|| CString::new(shown.replace('\0', "")).unwrap_or_default());
        Some((label_node, kept.as_ptr() as usize, label_dirty))
    }
}

static ROWS: OnceLock<Rows> = OnceLock::new();
static ORIGINAL: AtomicUsize = AtomicUsize::new(0);

extern "win64" fn on_apply_text(node: usize, display: usize, text: usize, dirty: u32) {
    // SAFETY: the host set `ORIGINAL` to the next function of this type before this one could run.
    let original: ApplyText = unsafe { std::mem::transmute(ORIGINAL.load(Ordering::Acquire)) };
    // A panic must not reach the title.
    let after = catch_unwind(AssertUnwindSafe(|| ROWS.get()?.on_text(node, display, text, dirty))).ok().flatten();
    original(node, display, text, dirty);
    if let Some((label, text, dirty)) = after {
        original(label, label + DISPLAY, text, dirty);
    }
}

/// Hooks the title's own function, if this is the build it is known in.
pub fn install_in_title(host: Host, saves: SaveList) -> Result<(), String> {
    let base = host.title_base();
    if base == 0 || APPLY_TEXT + APPLY_TEXT_BYTES.len() > host.title_image_size() as usize {
        return Err("no title".into());
    }
    let (target, mut found) = (base + APPLY_TEXT, [0; 8]);
    let more = &host.raw().detours_more;
    // SAFETY: `found` is writable for its length. PengVIn's jump is there by now, so the title's
    // file is asked, not its memory.
    let read = unsafe { (more.original_bytes)(more.ctx, target, found.as_mut_ptr(), found.len()) };
    if !read || found != APPLY_TEXT_BYTES {
        return Err("this version of the game or of PengVIn is not known".into());
    }
    install(host, target, saves)
}

/// Hooks the text function at `target`.
pub fn install(host: Host, target: usize, saves: SaveList) -> Result<(), String> {
    let memory = host.memory();
    let rows = Rows {
        read: Box::new(move |at, out| memory.read(at, out)),
        saves,
        rows: Mutex::default(),
        texts: Mutex::default(),
    };
    ROWS.set(rows).map_err(|_| "already hooked")?;
    let desc = DetourDesc {
        size: size_of::<DetourDesc>() as u32,
        flags: 0,
        target,
        expected: std::ptr::null(),
        expected_len: 0,
        detour: on_apply_text as *const () as usize,
        out_original: ORIGINAL.as_ptr(),
    };
    let (api, mut handle) = (&host.raw().detours, 0);
    // SAFETY: `desc` and `handle` live for the call, `ORIGINAL` for the process, and the detour has
    // the type of the function at `target`.
    match unsafe { (api.install)(api.ctx, &desc, &mut handle) } {
        HOOK_OK => Ok(()),
        code => Err(format!("the menu's text could not be hooked ({code})")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn save(label: &str, name: Option<&str>, host: &str) -> Shown {
        Shown { label: label.into(), date: "12/31/26".into(), hour: 21, minute: 5, name: name.map(Into::into), host: host.into() }
    }

    #[test]
    fn a_row_gets_its_saves_computer() {
        let saves = [save("Gone Fishing", None, "laptop"), save("(Autosave) Gone Fishing", None, "desktop"), save("Heist (Part 1)", Some("Mine"), "steam")];
        let text = |label| find(&saves, label, "12/31/26", "21:05");
        assert_eq!(text("Gone Fishing (3%)").as_deref(), Some("Gone Fishing (3%) - laptop"));
        assert_eq!(text("(Autosave) Gone Fishing (3%)").as_deref(), Some("(Autosave) Gone Fishing (3%) - desktop"));
        assert_eq!(text("Heist (Part 1) (12%)").as_deref(), Some("Mine (12%) - steam"));
        assert_eq!(find(&saves, "Gone Fishing (3%)", "12/31/26", "09:05").as_deref(), Some("Gone Fishing (3%) - laptop"));
        assert_eq!(find(&saves, "Gone Fishing (3%)", "12/30/26", "21:05"), None);
        // What is drawn is not taken for a label again, by this mod or by PengVIn.
        assert!(kind("Gone Fishing (3%) - laptop").is_none());
    }

    #[test]
    fn rows_that_look_the_same_show_no_computer_unless_it_is_one() {
        let (a, b) = (save("Heist", None, "laptop"), save("Heist", None, "desktop"));
        assert_eq!(find(&[a.clone(), b], "Heist (3%)", "12/31/26", "21:05"), None);
        assert!(find(&[a.clone(), a], "Heist (3%)", "12/31/26", "21:05").is_some());
    }
}
