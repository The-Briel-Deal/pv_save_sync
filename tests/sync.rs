use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use save_sync::sync::{Engine, Pulled, Shell, Trouble};
use save_sync::units;

const PROFILE: &str = "0009000000000001/00000000-0000-0000-0000-00007952987a";
const AUTO: &str = "SARC0015~f3ad35e1a05a7da0";
const SLOT: &str = "SARC0001~f3a9b5e1a0576e49";

struct Cloud {
    dir: tempfile::TempDir,
}

impl Cloud {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("home/.local/bin")).unwrap();
        let fake = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fake-rclone");
        fs::copy(fake, dir.path().join("home/.local/bin/rclone")).unwrap();
        Self { dir }
    }
    fn offline(&self, off: bool) {
        let flag = self.dir.path().join("offline");
        if off { fs::write(flag, "").unwrap() } else { fs::remove_file(flag).unwrap() }
    }
    fn objects(&self) -> PathBuf {
        self.dir.path().join("Saves/objects")
    }
}

impl Shell for Cloud {
    fn run(&self, script: &str, args: &[&str]) -> io::Result<(i32, String)> {
        let out = Command::new("sh")
            .args(["-c", script, "sh"])
            .args(args)
            .env("HOME", self.dir.path().join("home"))
            .env("FAKE_CLOUD", self.dir.path())
            .output()?;
        let said = [out.stdout, out.stderr].concat();
        Ok((out.status.code().unwrap_or(-1), String::from_utf8_lossy(&said).into_owned()))
    }
}

struct Pc {
    title: tempfile::TempDir,
    name: &'static str,
}

impl Pc {
    fn new(name: &'static str) -> Self {
        Self { title: tempfile::tempdir().unwrap(), name }
    }
    fn engine(&self) -> Engine {
        Engine::open(self.title.path(), &format!("id-{}", self.name), self.name, "pengvin:Saves").unwrap()
    }
    fn container(&self, name: &str) -> PathBuf {
        self.title.path().join("saves").join(PROFILE).join(name)
    }
    /// Saves as the title does: a new version, then the old one goes.
    fn save(&self, name: &str, data: &str, at: i64) {
        let dir = self.container(name);
        let last = version(&dir).unwrap_or(0);
        let new = dir.join(format!("v{}", last + 1));
        fs::create_dir_all(&new).unwrap();
        fs::write(new.join("0"), data).unwrap();
        fs::write(new.join("1"), "header").unwrap();
        let mut manifest = Vec::new();
        for s in [name.split('~').next().unwrap(), "Title", "Save Game Data", "Save Game Header"] {
            manifest.extend((s.len() as u32).to_le_bytes());
            manifest.extend(s.as_bytes());
        }
        fs::write(new.join("manifest"), manifest).unwrap();
        let time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(at as u64);
        fs::File::options().write(true).open(new.join("manifest")).unwrap().set_modified(time).unwrap();
        if last > 0 {
            fs::remove_dir_all(dir.join(format!("v{last}"))).unwrap();
        }
    }
    fn read(&self, name: &str) -> Option<String> {
        let dir = self.container(name);
        fs::read_to_string(dir.join(format!("v{}", version(&dir)?)).join("0")).ok()
    }
    /// Starts the game, plays `play`, ends it.
    fn session(&self, cloud: &Cloud, at: i64, play: impl FnOnce()) -> Result<Pulled, Trouble> {
        let mut engine = self.engine();
        let pulled = engine.pull(cloud, at, &at.to_string());
        play();
        engine.stage(at + 1).unwrap();
        if engine.waiting() {
            let _ = engine.upload().send(cloud);
        }
        pulled
    }
    fn backups(&self) -> usize {
        fn tars(dir: &Path) -> usize {
            fs::read_dir(dir).into_iter().flatten().flatten().map(|e| if e.path().is_dir() { tars(&e.path()) } else { usize::from(e.file_name() == "0") }).sum()
        }
        tars(&self.title.path().join("saves-before-sync"))
    }
}

fn version(dir: &Path) -> Option<u64> {
    fs::read_dir(dir).ok()?.flatten().filter_map(|e| e.file_name().to_str()?.strip_prefix('v')?.parse().ok()).max()
}

#[test]
fn a_save_follows_the_player_around_three_computers() {
    let (cloud, a, b, c) = (Cloud::new(), Pc::new("desktop"), Pc::new("laptop"), Pc::new("steam"));
    a.session(&cloud, 100, || a.save(AUTO, "one", 100)).unwrap();
    let got = b.session(&cloud, 200, || b.save(AUTO, "two", 200)).unwrap();
    assert_eq!((got.changed, got.from.as_deref(), got.conflicts), (1, Some("desktop"), 0));
    let got = c.session(&cloud, 300, || c.save(AUTO, "three", 300)).unwrap();
    assert_eq!(got.from.as_deref(), Some("laptop"));
    let got = a.session(&cloud, 400, || {}).unwrap();
    assert_eq!((got.changed, got.from.as_deref(), got.conflicts), (1, Some("steam"), 0));
    assert_eq!(a.read(AUTO).as_deref(), Some("three"));
    // The one it replaced is kept.
    assert_eq!(a.backups(), 1);
    // Nothing new: nothing to do.
    assert_eq!(a.session(&cloud, 500, || {}).unwrap(), Pulled::default());
}

#[test]
fn a_wrong_clock_does_not_bring_back_an_older_save() {
    let (cloud, a, b) = (Cloud::new(), Pc::new("a"), Pc::new("b"));
    a.session(&cloud, 9000, || a.save(AUTO, "clock ahead", 9000)).unwrap();
    b.session(&cloud, 100, || b.save(AUTO, "later", 100)).unwrap();
    a.session(&cloud, 9100, || {}).unwrap();
    assert_eq!(a.read(AUTO).as_deref(), Some("later"));
}

#[test]
fn played_apart_the_later_save_wins_everywhere_and_the_other_is_kept() {
    let (cloud, a, b) = (Cloud::new(), Pc::new("a"), Pc::new("b"));
    a.session(&cloud, 100, || a.save(AUTO, "base", 100)).unwrap();
    b.session(&cloud, 150, || {}).unwrap();
    cloud.offline(true);
    assert!(matches!(b.session(&cloud, 200, || b.save(AUTO, "on the train", 200)), Err(Trouble::Unreachable(_))));
    assert_eq!(b.read(AUTO).as_deref(), Some("on the train"));
    cloud.offline(false);
    a.session(&cloud, 300, || { a.save(AUTO, "at home", 300); a.save(SLOT, "slot", 300) }).unwrap();
    let got = b.session(&cloud, 400, || {}).unwrap();
    assert_eq!((got.changed, got.conflicts), (2, 1));
    assert_eq!((b.read(AUTO).as_deref(), b.read(SLOT).as_deref()), (Some("at home"), Some("slot")));
    assert_eq!(b.backups(), 1);
    assert_eq!(a.session(&cloud, 500, || {}).unwrap().changed, 0);
    assert_eq!(a.read(AUTO).as_deref(), Some("at home"));
}

#[test]
fn offline_play_is_sent_at_the_next_start() {
    let (cloud, a, b) = (Cloud::new(), Pc::new("a"), Pc::new("b"));
    a.session(&cloud, 100, || a.save(AUTO, "base", 100)).unwrap();
    cloud.offline(true);
    a.session(&cloud, 200, || a.save(AUTO, "offline", 200)).unwrap_err();
    cloud.offline(false);
    a.session(&cloud, 300, || {}).unwrap();
    b.session(&cloud, 400, || {}).unwrap();
    assert_eq!(b.read(AUTO).as_deref(), Some("offline"));
}

#[test]
fn joining_takes_the_clouds_saves_and_adds_its_own() {
    let (cloud, a, b) = (Cloud::new(), Pc::new("a"), Pc::new("b"));
    a.session(&cloud, 100, || a.save(AUTO, "main story", 100)).unwrap();
    b.save(AUTO, "a try-out", 5000);
    b.save(SLOT, "only here", 5000);
    let got = b.session(&cloud, 6000, || {}).unwrap();
    assert_eq!((got.changed, got.conflicts, b.backups()), (1, 1, 1));
    assert_eq!(b.read(AUTO).as_deref(), Some("main story"));
    a.session(&cloud, 7000, || {}).unwrap();
    assert_eq!(a.read(SLOT).as_deref(), Some("only here"));
}

#[test]
fn a_deleted_save_goes_everywhere_but_a_wiped_folder_comes_back() {
    let (cloud, a, b) = (Cloud::new(), Pc::new("a"), Pc::new("b"));
    a.session(&cloud, 100, || { a.save(AUTO, "auto", 100); a.save(SLOT, "slot", 100) }).unwrap();
    b.session(&cloud, 200, || fs::remove_dir_all(b.container(SLOT)).unwrap()).unwrap();
    a.session(&cloud, 300, || {}).unwrap();
    assert_eq!((a.read(SLOT), a.read(AUTO).as_deref()), (None, Some("auto")));
    assert_eq!(a.backups(), 1);
    fs::remove_dir_all(a.title.path().join("saves")).unwrap();
    a.session(&cloud, 400, || {}).unwrap();
    assert_eq!(a.read(AUTO).as_deref(), Some("auto"));
    // And emptied while the game runs, it deletes nothing elsewhere.
    a.session(&cloud, 500, || fs::remove_dir_all(a.title.path().join("saves")).unwrap()).unwrap();
    b.session(&cloud, 600, || {}).unwrap();
    assert_eq!(b.read(AUTO).as_deref(), Some("auto"));
}

#[test]
fn a_missing_or_damaged_upload_leaves_the_save_here_alone() {
    let (cloud, a, b) = (Cloud::new(), Pc::new("a"), Pc::new("b"));
    a.session(&cloud, 100, || a.save(AUTO, "one", 100)).unwrap();
    b.session(&cloud, 150, || {}).unwrap();
    let before: Vec<_> = fs::read_dir(cloud.objects()).unwrap().flatten().map(|e| e.path()).collect();
    a.session(&cloud, 200, || a.save(AUTO, "two", 200)).unwrap();
    let new = fs::read_dir(cloud.objects()).unwrap().flatten().map(|e| e.path()).find(|p| !before.contains(p)).unwrap();
    let whole = fs::read(&new).unwrap();
    for broken in [None, Some(&whole[..700])] {
        match broken { None => fs::remove_file(&new).unwrap(), Some(half) => fs::write(&new, half).unwrap() }
        let got = b.session(&cloud, 300, || {}).unwrap();
        assert_eq!((got.changed, got.skipped.len(), b.read(AUTO).as_deref()), (0, 1, Some("one")));
    }
    fs::write(&new, whole).unwrap();
    b.session(&cloud, 400, || {}).unwrap();
    assert_eq!(b.read(AUTO).as_deref(), Some("two"));
}

#[test]
fn settings_stay_and_playthroughs_and_their_names_travel() {
    let (cloud, a, b) = (Cloud::new(), Pc::new("a"), Pc::new("b"));
    let extra = format!("../{}.playthroughs", PROFILE.rsplit('/').next().unwrap());
    let story = format!("{extra}/Second/.pages/2/{SLOT}");
    a.session(&cloud, 100, || {
        a.save(AUTO, "auto", 100);
        a.save("SettingsProfileSettings~0b4e25fca06268d0", "brightness", 100);
        a.save(&story, "page two", 100);
        fs::write(a.container(&extra).join("names"), "SARC0001\tHeist").unwrap();
        fs::write(a.container(&extra).join("active"), "Second").unwrap();
    }).unwrap();
    b.session(&cloud, 200, || {}).unwrap();
    assert_eq!(b.read(&story).as_deref(), Some("page two"));
    assert_eq!(fs::read_to_string(b.container(&extra).join("names")).unwrap(), "SARC0001\tHeist");
    assert!(!b.container(&extra).join("active").exists());
    assert!(!b.container("SettingsProfileSettings~0b4e25fca06268d0").exists());
}

#[test]
fn the_last_save_is_sent_after_the_game_has_ended() {
    let (cloud, a, b) = (Cloud::new(), Pc::new("a"), Pc::new("b"));
    let mut engine = a.engine();
    engine.pull(&cloud, 100, "100").unwrap();
    a.save(AUTO, "at exit", 100);
    engine.stage(101).unwrap();
    engine.upload().send_after_exit(&cloud).unwrap();
    let head = cloud.dir.path().join("Saves/heads/id-a.json");
    for _ in 0..100 {
        if head.exists() { break }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    std::thread::sleep(std::time::Duration::from_millis(100));
    b.session(&cloud, 200, || {}).unwrap();
    assert_eq!(b.read(AUTO).as_deref(), Some("at exit"));
}

#[test]
fn tidying_removes_only_old_saves_nobody_has() {
    let (cloud, a) = (Cloud::new(), Pc::new("a"));
    a.session(&cloud, 100, || a.save(AUTO, "one", 100)).unwrap();
    a.session(&cloud, 200, || a.save(AUTO, "two", 200)).unwrap();
    let long_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(40 * 86400);
    for e in fs::read_dir(cloud.objects()).unwrap().flatten() {
        fs::File::options().write(true).open(e.path()).unwrap().set_modified(long_ago).unwrap();
    }
    assert_eq!(fs::read_dir(cloud.objects()).unwrap().count(), 2);
    let mut engine = a.engine();
    engine.pull(&cloud, 300, "300").unwrap();
    engine.tidy().unwrap().unwrap().run(&cloud).unwrap();
    assert_eq!(fs::read_dir(cloud.objects()).unwrap().count(), 1);
    let b = Pc::new("b");
    b.session(&cloud, 400, || {}).unwrap();
    assert_eq!(b.read(AUTO).as_deref(), Some("two"));
}

#[test]
fn a_missing_rclone_is_said_and_keys_never_leave_the_save_folder() {
    let (cloud, a) = (Cloud::new(), Pc::new("a"));
    fs::write(cloud.dir.path().join("home/.local/bin/rclone"), "#!/bin/sh\necho \"didn't find section in config file\"; exit 1").unwrap();
    assert!(matches!(a.session(&cloud, 100, || {}), Err(Trouble::NotSetUp(_))));
    for bad in ["../SARC0015~f3ad35e1a05a7da0", "/etc/SARC0015~f3ad35e1a05a7da0", "a/../../x.playthroughs/names", "names", "x.playthroughs/active", ""] {
        assert!(!units::key_ok(bad), "{bad}");
    }
    assert!(units::key_ok(&format!("{PROFILE}/{AUTO}")));
}

fn made_by(engine: &Engine, name: &str) -> Option<String> {
    engine.origins().unwrap().get(&format!("{PROFILE}/{name}")).and_then(|(_, by)| by.clone())
}

#[test]
fn a_save_keeps_the_computer_it_was_made_on() {
    let (cloud, a, b) = (Cloud::new(), Pc::new("desktop"), Pc::new("steam"));
    a.session(&cloud, 100, || { a.save(AUTO, "auto", 100); a.save(SLOT, "slot", 100) }).unwrap();
    b.session(&cloud, 200, || b.save(AUTO, "auto 2", 200)).unwrap();
    let mut engine = a.engine();
    engine.pull(&cloud, 300, "300").unwrap();
    assert_eq!(made_by(&engine, AUTO).as_deref(), Some("steam"));
    assert_eq!(made_by(&engine, SLOT).as_deref(), Some("desktop"));
    assert!(Pc::new("new").engine().origins().is_none());
}

#[test]
fn saves_synced_by_the_first_version_still_tell_their_computer() {
    let (cloud, a, b) = (Cloud::new(), Pc::new("desktop"), Pc::new("steam"));
    a.session(&cloud, 100, || { a.save(AUTO, "auto", 100); a.save(SLOT, "slot", 100) }).unwrap();
    b.session(&cloud, 200, || b.save(AUTO, "auto 2", 200)).unwrap();
    // As 0.1 wrote them: no `by`, no `machines`.
    let strip = |file: &Path| {
        let mut head: serde_json::Value = serde_json::from_slice(&fs::read(file).unwrap()).unwrap();
        head.as_object_mut().unwrap().remove("machines");
        for unit in head["units"].as_object_mut().unwrap().values_mut() {
            unit.as_object_mut().unwrap().remove("by").unwrap();
        }
        fs::write(file, head.to_string()).unwrap();
    };
    strip(&cloud.dir.path().join("Saves/heads/id-desktop.json"));
    strip(&cloud.dir.path().join("Saves/heads/id-steam.json"));
    strip(&a.title.path().join("save-sync/state.json"));
    let mut engine = a.engine();
    engine.pull(&cloud, 300, "300").unwrap();
    assert_eq!(made_by(&engine, AUTO).as_deref(), Some("steam"));
    assert_eq!(made_by(&engine, SLOT).as_deref(), Some("desktop"));
}
