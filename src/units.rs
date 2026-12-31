//! What is synced, as the title's save store (`xgamesave` in PengVIn) keeps it on disk.
//!
//! A *unit* is one save container (`SARC0015~<hash>/v217/{manifest,0,1}`) or one of the small text
//! files naming saves and playthroughs. A container's version number is counted by each computer
//! on its own, so it is never compared or sent: a unit is known by what is in it.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};

use sha2::{Digest, Sha256};

pub(crate) const MANIFEST: &str = "manifest";
/// Brightness, controls and the like: each computer keeps its own.
const KEPT_LOCAL: &str = "SettingsProfileSettings~";
const TEXT_FILES: [&str; 2] = ["names", "main-name"];
const DEPTH: usize = 8;
/// More than any save holds; a larger object is not one of ours.
const MOST_BYTES: u64 = 64 << 20;

/// Where a unit is now, cheap to compare: a save changes its version, a text file its time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Place {
    pub key: String,
    pub(crate) path: PathBuf,
    modified_ns: i128,
}

/// A unit's files, sorted by name, and when it was saved (Unix seconds).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Content {
    pub files: Vec<(String, Vec<u8>)>,
    pub modified: i64,
}

pub fn is_container(key: &str) -> bool {
    let name = key.rsplit('/').next().unwrap_or(key);
    name.rsplit_once('~').is_some_and(|(_, h)| h.len() == 16 && h.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn version_number(name: &str) -> Option<u64> {
    let n = name.strip_prefix('v')?.parse::<u64>().ok()?;
    (n > 0 && format!("v{n}") == name).then_some(n)
}

/// Whether a key from another computer names a unit we would sync ourselves: never a path that
/// leaves the save folder.
pub fn key_ok(key: &str) -> bool {
    let plain = Path::new(key).components().all(|c| matches!(c, Component::Normal(_)))
        && !key.is_empty()
        && !key.contains(['\\', '\0'])
        && !key.contains("//");
    let name = key.rsplit('/').next().unwrap_or(key);
    let text = TEXT_FILES.contains(&name) && key.split('/').any(|part| part.ends_with(".playthroughs"));
    plain && !name.starts_with(KEPT_LOCAL) && (is_container(key) || text)
}

/// The blobs' names in a manifest, whose length-prefixed strings are the save's name, its title,
/// then these.
pub(crate) fn blob_names(manifest: &[u8]) -> Option<Vec<&[u8]>> {
    let (mut rest, mut strings) = (manifest, Vec::new());
    while !rest.is_empty() {
        let len = u32::from_le_bytes(rest.get(..4)?.try_into().ok()?) as usize;
        let end = 4usize.checked_add(len)?;
        strings.push(rest.get(4..end)?);
        rest = &rest[end..];
    }
    (strings.len() >= 2).then(|| strings.split_off(2))
}

fn blob_count(manifest: &[u8]) -> Option<usize> {
    blob_names(manifest).map(|names| names.len())
}

fn modified_ns(path: &Path) -> io::Result<i128> {
    let time = fs::metadata(path)?.modified()?;
    Ok(match time.duration_since(std::time::UNIX_EPOCH) {
        Ok(d) => d.as_nanos() as i128,
        Err(e) => -(e.duration().as_nanos() as i128),
    })
}

fn versions(container: &Path) -> io::Result<Vec<u64>> {
    let mut all = Vec::new();
    for entry in fs::read_dir(container)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            all.extend(entry.file_name().to_str().and_then(version_number));
        }
    }
    all.sort_unstable_by(|a, b| b.cmp(a));
    Ok(all)
}

/// The newest whole version, as the title would pick it.
fn newest(container: &Path) -> io::Result<Option<PathBuf>> {
    let all = versions(container)?;
    let any = !all.is_empty();
    for number in all {
        let version = container.join(format!("v{number}"));
        let whole = fs::read(version.join(MANIFEST))
            .ok()
            .and_then(|m| blob_count(&m))
            .is_some_and(|n| (0..n).all(|i| version.join(i.to_string()).is_file()));
        if whole {
            return Ok(Some(version));
        }
    }
    if any {
        // There, but not readable: that is not the same as deleted.
        return Err(io::Error::new(io::ErrorKind::InvalidData, format!("no whole version in {}", container.display())));
    }
    Ok(None)
}

/// Every unit under `root` (`<title>/saves`). An error means "unknown", never "deleted".
pub fn scan(root: &Path) -> io::Result<Vec<Place>> {
    let mut out = Vec::new();
    if root.is_dir() {
        walk(root, "", 0, &mut out)?;
    }
    out.sort_by(|a, b| a.key.cmp(&b.key));
    Ok(out)
}

fn walk(dir: &Path, prefix: &str, depth: usize, out: &mut Vec<Place>) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if name.ends_with(".new") || name.ends_with(".gone") {
            continue;
        }
        let key = if prefix.is_empty() { name.to_owned() } else { format!("{prefix}/{name}") };
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            if is_container(&key) {
                if key_ok(&key)
                    && let Some(version) = newest(&path)?
                {
                    let modified_ns = modified_ns(&version.join(MANIFEST))?;
                    out.push(Place { key, path: version, modified_ns });
                }
            } else if depth < DEPTH {
                walk(&path, &key, depth + 1, out)?;
            }
        } else if key_ok(&key) {
            let modified_ns = modified_ns(&path)?;
            out.push(Place { key, path, modified_ns });
        }
    }
    Ok(())
}

impl Place {
    pub fn read(&self) -> io::Result<Content> {
        let mut files = Vec::new();
        if is_container(&self.key) {
            let manifest = fs::read(self.path.join(MANIFEST))?;
            let blobs = blob_count(&manifest).ok_or(io::ErrorKind::InvalidData)?;
            for i in 0..blobs {
                files.push((i.to_string(), fs::read(self.path.join(i.to_string()))?));
            }
            files.push((MANIFEST.to_owned(), manifest));
        } else {
            files.push(("text".to_owned(), fs::read(&self.path)?));
        }
        files.sort();
        Ok(Content { files, modified: (self.modified_ns / 1_000_000_000) as i64 })
    }
}

impl Content {
    pub fn hash(&self) -> String {
        let mut sha = Sha256::new();
        for (name, data) in &self.files {
            sha.update((name.len() as u64).to_le_bytes());
            sha.update(name);
            sha.update((data.len() as u64).to_le_bytes());
            sha.update(data);
        }
        sha.finalize().iter().map(|b| format!("{b:02x}")).collect()
    }

    /// A plain tar, so a save can be taken out of the cloud by hand.
    pub fn pack(&self) -> io::Result<Vec<u8>> {
        let mut tar = tar::Builder::new(Vec::new());
        for (name, data) in &self.files {
            let mut header = tar::Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_mode(0o644);
            header.set_mtime(self.modified.max(0) as u64);
            tar.append_data(&mut header, name, data.as_slice())?;
        }
        tar.into_inner()
    }

    pub fn unpack(bytes: &[u8], modified: i64) -> io::Result<Self> {
        let mut files = Vec::new();
        for entry in tar::Archive::new(bytes).entries()? {
            let entry = entry?;
            let name = entry.path()?.to_str().ok_or(io::ErrorKind::InvalidData)?.to_owned();
            let known = name == MANIFEST || name == "text" || name.parse::<u32>().is_ok_and(|n| n.to_string() == name);
            if !known || entry.size() > MOST_BYTES {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "not a save"));
            }
            let mut data = Vec::new();
            entry.take(MOST_BYTES).read_to_end(&mut data)?;
            files.push((name, data));
        }
        files.sort();
        Ok(Self { files, modified })
    }

    /// Whether this can stand as the unit `key`: a container needs every blob its manifest names.
    fn fits(&self, key: &str) -> bool {
        let has = |n: &str| self.files.iter().any(|(f, _)| f == n);
        if !is_container(key) {
            return self.files.len() == 1 && has("text");
        }
        self.files.iter().find(|(n, _)| n == MANIFEST).and_then(|(_, m)| blob_count(m)).is_some_and(|blobs| {
            blobs > 0 && self.files.len() == blobs + 1 && (0..blobs).all(|i| has(&i.to_string()))
        })
    }

    /// Makes this the unit `key`. A container is written beside the version it replaces and takes
    /// its place in one rename, as the title's own saves do.
    pub fn install(&self, root: &Path, key: &str) -> io::Result<()> {
        if !key_ok(key) || !self.fits(key) {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "not a whole save"));
        }
        let path = root.join(key);
        let time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(self.modified.max(0) as u64);
        if !is_container(key) {
            let staged = path.with_extension("new");
            fs::create_dir_all(path.parent().ok_or(io::ErrorKind::InvalidInput)?)?;
            write_synced(&staged, &self.files[0].1)?.set_modified(time)?;
            return fs::rename(staged, path);
        }
        fs::create_dir_all(&path)?;
        let old = versions(&path)?;
        let number = old.first().copied().unwrap_or(0) + 1;
        let staged = path.join(format!("v{number}.new"));
        if staged.exists() {
            fs::remove_dir_all(&staged)?;
        }
        fs::create_dir(&staged)?;
        for (name, data) in &self.files {
            write_synced(&staged.join(name), data)?.set_modified(time)?;
        }
        File::open(&staged)?.sync_all()?;
        fs::rename(&staged, path.join(format!("v{number}")))?;
        File::open(&path)?.sync_all()?;
        for version in old {
            // Left behind, the title removes it at its next read.
            let _ = fs::remove_dir_all(path.join(format!("v{version}")));
        }
        Ok(())
    }

    /// Keeps a copy in the layout the launcher's "import saves" reads.
    pub fn keep(&self, folder: &Path, key: &str) -> io::Result<()> {
        let to = folder.join(key);
        let dir = if is_container(key) { to.join("v1") } else { to.parent().unwrap_or(folder).to_owned() };
        fs::create_dir_all(&dir)?;
        for (name, data) in &self.files {
            let file = if is_container(key) { dir.join(name) } else { to.clone() };
            write_synced(&file, data)?;
        }
        Ok(())
    }
}

pub fn remove(root: &Path, key: &str) -> io::Result<()> {
    let path = root.join(key);
    if !is_container(key) {
        return fs::remove_file(path);
    }
    let gone = path.with_extension("gone");
    if gone.exists() {
        fs::remove_dir_all(&gone)?;
    }
    fs::rename(&path, &gone)?;
    fs::remove_dir_all(gone)
}

fn write_synced(path: &Path, data: &[u8]) -> io::Result<File> {
    let mut file = File::create(path)?;
    file.write_all(data)?;
    file.sync_all()?;
    Ok(file)
}

/// Written beside `path` first, so a crash leaves the old file or the new one.
pub fn write_whole(path: &Path, data: &[u8]) -> io::Result<()> {
    fs::create_dir_all(path.parent().ok_or(io::ErrorKind::InvalidInput)?)?;
    let staged = path.with_extension("tmp");
    write_synced(&staged, data)?;
    fs::rename(staged, path)
}
