//! Statements on disk, and the evidence chain.
//!
//! Each statement has a folder. `ledger.jsonl` is an append-only chain of hashes: it
//! never holds the words or the voice, so their content can be deleted after the
//! retention period while the chain still verifies.

use crate::audio::{UserError, user};
use crate::models::hex;
use crate::text::{Group, Word, icam_draft};
use crate::worker::Transcript;
use anyhow::{Context, Result};
use chrono::{Days, Local, NaiveDate, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const FILES: [&str; 4] = ["audio.wav", "raw.txt", "corrected.txt", "record.json"];
const DRAFT: &str = "draft.json";
/// Photos of one statement, at most.
pub const MAX_PHOTOS: usize = 10;
/// Recordings that were never sealed are deleted after this many days.
const DRAFT_DAYS: u64 = 7;

pub struct Store {
    root: PathBuf,
    /// Taken by everything that changes the store. The file lock does the same
    /// between this server and the command line.
    lock: Mutex<()>,
}

/// What is known before the statement is sealed.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Draft {
    pub seconds: f64,
    pub model: String,
    pub language: String,
    pub words: Vec<Word>,
    pub notices: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Record {
    pub id: String,
    pub speaker: String,
    pub reviewer: String,
    pub sealed_at: String,
    pub seconds: f64,
    pub model: String,
    pub language: String,
    pub recording_consent: bool,
    pub notices: Vec<String>,
    pub icam_draft: Vec<Group>,
    /// The machine's words with their times, to find a passage in the recording.
    #[serde(default)]
    pub words: Vec<Word>,
}

pub struct Statement {
    pub record: Record,
    pub raw: String,
    pub corrected: String,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Entry {
    pub seq: u64,
    pub event: String,
    pub id: String,
    pub time: String,
    #[serde(default)]
    pub files: BTreeMap<String, String>,
    pub hash: String,
}

impl Entry {
    /// The names of the photos, in the order they were added.
    pub fn photos(&self) -> Vec<&str> {
        let mut names: Vec<(usize, &str)> = self
            .files
            .keys()
            .filter_map(|k| Some((photo_number(k)?, k.as_str())))
            .collect();
        names.sort_unstable();
        names.into_iter().map(|(_, name)| name).collect()
    }
}

fn sha(data: &[u8]) -> String {
    hex(&Sha256::digest(data))
}

fn genesis() -> String {
    "0".repeat(64)
}

fn is_id(id: &str) -> bool {
    let b = id.as_bytes();
    b.len() == 17
        && b[8] == b'-'
        && b[..8].iter().all(u8::is_ascii_digit)
        && b[9..]
            .iter()
            .all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
}

/// The number of a photo from its file name, such as `photo-1.jpg`.
fn photo_number(name: &str) -> Option<usize> {
    let rest = name.strip_prefix("photo-")?;
    let n = rest
        .strip_suffix(".jpg")
        .or_else(|| rest.strip_suffix(".png"))?;
    (1..=MAX_PHOTOS).find(|i| i.to_string() == n)
}

pub fn random_hex(bytes: usize) -> String {
    let mut b = vec![0; bytes];
    getrandom::fill(&mut b).expect("the system has random numbers");
    hex(&b)
}

/// Write a file so that it survives a power cut once this returns.
fn write_safely(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let mut f = File::create(path)?;
    f.write_all(data)?;
    f.sync_all()
}

fn sync_folder(path: &Path) {
    #[cfg(unix)]
    if let Ok(f) = File::open(path) {
        let _ = f.sync_all();
    }
    #[cfg(not(unix))]
    let _ = path;
}

struct Locked<'a> {
    _here: std::sync::MutexGuard<'a, ()>,
    _file: File,
}

impl Store {
    pub fn open(root: &Path) -> Result<Self> {
        fs::create_dir_all(root).with_context(|| format!("can't create {}", root.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(root, fs::Permissions::from_mode(0o700))
                .with_context(|| format!("{} belongs to someone else", root.display()))?;
        }
        let store = Self {
            root: root.into(),
            lock: Mutex::new(()),
        };
        store.repair()?;
        Ok(store)
    }

    fn lock(&self) -> Result<Locked<'_>> {
        let here = self
            .lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let file = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.root.join("lock"))?;
        file.lock()?;
        Ok(Locked {
            _here: here,
            _file: file,
        })
    }

    fn ledger(&self) -> PathBuf {
        self.root.join("ledger.jsonl")
    }

    /// A power cut can leave the last ledger line half written. Its statement was
    /// never reported as sealed, so the piece is moved aside. A complete line is never
    /// touched, whatever it says.
    fn repair(&self) -> Result<()> {
        let _lock = self.lock()?;
        let Ok(data) = fs::read(self.ledger()) else {
            return Ok(());
        };
        let whole = data.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
        if whole < data.len() {
            let aside = self.root.join(format!("ledger.torn-{}", random_hex(4)));
            write_safely(&aside, &data[whole..])?;
            let f = File::options().write(true).open(self.ledger())?;
            f.set_len(whole as u64)?;
            f.sync_all()?;
            eprintln!(
                "The last ledger line was incomplete and is now in {}",
                aside.display()
            );
        }
        Ok(())
    }

    fn folder(&self, id: &str) -> Result<PathBuf> {
        if !is_id(id) {
            user("Unknown statement.")?;
        }
        Ok(self.root.join(id))
    }

    /// The ledger, and the problem that stops it from being trusted, if any.
    fn chain(&self) -> (Vec<Entry>, Option<String>) {
        let data = match fs::read_to_string(self.ledger()) {
            Ok(data) => data,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (Vec::new(), None),
            Err(_) => return (Vec::new(), Some("The ledger file can't be read.".into())),
        };
        let mut entries: Vec<Entry> = Vec::new();
        for (n, line) in data.lines().enumerate() {
            let prev = entries.last().map_or_else(genesis, |e| e.hash.clone());
            match check_line(line, n as u64, &prev) {
                Some(entry) => entries.push(entry),
                None => {
                    let what =
                        format!("Ledger entry {n} was changed, or one before it was removed.");
                    return (entries, Some(what));
                }
            }
        }
        (entries, None)
    }

    fn append(&self, mut body: Map<String, Value>) -> Result<String> {
        let (entries, problem) = self.chain();
        if let Some(problem) = problem {
            // Never build on a chain that is already broken
            user(format!(
                "{problem} Nothing can be sealed until this is looked into."
            ))?;
        }
        body.insert("seq".into(), json!(entries.len()));
        body.insert(
            "prev".into(),
            json!(entries.last().map_or_else(genesis, |e| e.hash.clone())),
        );
        body.insert(
            "time".into(),
            json!(Utc::now().to_rfc3339_opts(SecondsFormat::Secs, false)),
        );
        // serde_json writes the keys in order, without spaces: one form for one entry
        let hash = sha(Value::Object(body.clone()).to_string().as_bytes());
        body.insert("hash".into(), json!(hash));
        let mut line = Value::Object(body).to_string();
        line.push('\n');
        let mut f = File::options()
            .create(true)
            .append(true)
            .open(self.ledger())?;
        let before = f.metadata()?.len();
        if let Err(e) = f.write_all(line.as_bytes()).and_then(|()| f.sync_all()) {
            let _ = f.set_len(before); // a full disk must not leave half a line
            return Err(e.into());
        }
        sync_folder(&self.root);
        Ok(hash)
    }

    /// Keep a recording while it is transcribed and corrected.
    pub fn create(&self, wav: &[u8]) -> Result<(String, PathBuf)> {
        let id = format!("{}-{}", Local::now().format("%Y%m%d"), random_hex(4));
        let folder = self.folder(&id)?;
        fs::create_dir(&folder)?;
        let audio = folder.join("audio.wav");
        if let Err(e) = write_safely(&audio, wav) {
            self.discard(&id);
            return Err(e.into());
        }
        Ok((id, audio))
    }

    pub fn discard(&self, id: &str) {
        if let Ok(folder) = self.folder(id) {
            let _ = fs::remove_dir_all(folder);
        }
    }

    pub fn transcribed(
        &self,
        id: &str,
        t: &Transcript,
        seconds: f64,
        model: &str,
        language: &str,
    ) -> Result<()> {
        let folder = self.folder(id)?;
        let draft = Draft {
            seconds: (seconds * 10.0).round() / 10.0,
            model: model.into(),
            language: language.into(),
            words: t.words.clone(),
            notices: t.notices.clone(),
        };
        write_safely(&folder.join("raw.txt"), t.text.as_bytes())?;
        write_safely(&folder.join(DRAFT), &serde_json::to_vec(&draft)?)?;
        Ok(())
    }

    pub fn draft(&self, id: &str) -> Result<Draft> {
        let data = fs::read(self.folder(id)?.join(DRAFT))
            .map_err(|_| UserError("This statement is not waiting to be sealed.".into()))?;
        Ok(serde_json::from_slice(&data)?)
    }

    /// The folder and draft of a statement that can still change. Call it under the lock.
    fn unsealed(&self, id: &str) -> Result<(PathBuf, Draft)> {
        let folder = self.folder(id)?;
        if self.chain().0.iter().any(|e| e.id == id) {
            user("This statement is already sealed.")?;
        }
        Ok((folder, self.draft(id)?))
    }

    /// Keep photo `n` until the statement is sealed. The bytes stay as the camera made
    /// them. Sending it again replaces it, so that a tablet can safely try again.
    pub fn add_photo(&self, id: &str, n: usize, data: &[u8]) -> Result<()> {
        if !(1..=MAX_PHOTOS).contains(&n) {
            user(format!("A statement can have {MAX_PHOTOS} photos."))?;
        }
        let kind = if data.starts_with(b"\xff\xd8\xff") {
            "jpg"
        } else if data.starts_with(b"\x89PNG\r\n\x1a\n") {
            "png"
        } else {
            return user("A photo must be a JPEG or PNG file.")?;
        };
        let _lock = self.lock()?;
        let (folder, _) = self.unsealed(id)?;
        for (name, number) in photo_files(&folder)? {
            if number == n {
                fs::remove_file(folder.join(name))?;
            }
        }
        write_safely(&folder.join(format!("photo-{n}.{kind}")), data)?;
        Ok(())
    }

    /// Seal the statement with its photos 1 to `photos`.
    pub fn seal(
        &self,
        id: &str,
        corrected: &str,
        speaker: &str,
        reviewer: &str,
        photos: usize,
    ) -> Result<String> {
        let _lock = self.lock()?;
        let (folder, draft) = self.unsealed(id)?;
        let mut names: Vec<String> = FILES.map(String::from).into();
        for (name, number) in photo_files(&folder)? {
            if number <= photos {
                names.push(name);
            } else {
                fs::remove_file(folder.join(name))?; // taken off the statement again
            }
        }
        if names.len() != FILES.len() + photos {
            user("A photo is missing. Try again.")?;
        }
        let record = Record {
            id: id.into(),
            speaker: speaker.into(),
            reviewer: reviewer.into(),
            sealed_at: Local::now().to_rfc3339_opts(SecondsFormat::Secs, false),
            seconds: draft.seconds,
            model: draft.model,
            language: draft.language,
            recording_consent: true,
            notices: draft.notices,
            icam_draft: icam_draft(corrected),
            words: draft.words,
        };
        write_safely(&folder.join("corrected.txt"), corrected.as_bytes())?;
        write_safely(
            &folder.join("record.json"),
            &serde_json::to_vec_pretty(&record)?,
        )?;
        sync_folder(&folder);
        let mut files = Map::new();
        for name in names {
            let hash = file_hash(&folder.join(&name))?;
            files.insert(name, json!(hash));
        }
        let mut body = Map::new();
        body.insert("event".into(), json!("sealed"));
        body.insert("id".into(), json!(id));
        body.insert("files".into(), Value::Object(files));
        let hash = self.append(body)?;
        let _ = fs::remove_file(folder.join(DRAFT));
        Ok(hash)
    }

    fn check_files(&self, entry: &Entry) -> Vec<String> {
        let mut problems = Vec::new();
        for (name, hash) in &entry.files {
            let path = self.root.join(&entry.id).join(name);
            match file_hash(&path) {
                Ok(h) if h == *hash => {}
                Ok(_) => {
                    problems.push(format!("{}: {name} was changed after sealing.", entry.id));
                }
                Err(_) => problems.push(format!("{}: {name} is missing.", entry.id)),
            }
        }
        problems
    }

    /// Check the chain only. Fast, whatever the number of statements.
    pub fn verify_chain(&self) -> Vec<String> {
        self.chain().1.into_iter().collect()
    }

    /// Check the chain and every file. Reads everything.
    pub fn verify(&self) -> Vec<String> {
        // Not under the lock: it can take minutes, and sealing must go on
        let mut problems = self.verify_chain();
        for entry in self.sealed() {
            let found = self.check_files(&entry);
            // It may have been deleted by retention in the meantime
            if !found.is_empty() && self.sealed().contains(&entry) {
                problems.extend(found);
            }
        }
        problems
    }

    pub fn verify_one(&self, id: &str) -> Vec<String> {
        let mut problems = self.verify_chain();
        for entry in self.sealed().iter().filter(|e| e.id == id) {
            problems.extend(self.check_files(entry));
        }
        problems
    }

    pub fn head(&self) -> (usize, String) {
        let entries = self.chain().0;
        (
            entries.len(),
            entries.last().map_or_else(genesis, |e| e.hash.clone()),
        )
    }

    /// Sealed statements whose content is still here, newest first.
    pub fn sealed(&self) -> Vec<Entry> {
        let entries = self.chain().0;
        let purged: std::collections::HashSet<String> = entries
            .iter()
            .filter(|e| e.event == "purged")
            .map(|e| e.id.clone())
            .collect();
        entries
            .into_iter()
            .rev()
            .filter(|e| e.event == "sealed" && !purged.contains(&e.id))
            .collect()
    }

    pub fn load(&self, id: &str) -> Result<Statement> {
        let folder = self.folder(id)?;
        let read = |name: &str| {
            fs::read_to_string(folder.join(name))
                .map_err(|_| UserError("This statement can't be read.".into()))
        };
        Ok(Statement {
            record: serde_json::from_str(&read("record.json")?)
                .map_err(|_| UserError("This statement can't be read.".into()))?,
            raw: read("raw.txt")?,
            corrected: read("corrected.txt")?,
        })
    }

    pub fn audio(&self, id: &str) -> Result<PathBuf> {
        Ok(self.folder(id)?.join("audio.wav"))
    }

    /// Photo `n` of a sealed statement, and its media type.
    pub fn photo(&self, entry: &Entry, n: usize) -> Option<(PathBuf, &'static str)> {
        let name = entry
            .files
            .keys()
            .find(|name| photo_number(name) == Some(n))?;
        let kind = if name.ends_with(".png") {
            "image/png"
        } else {
            "image/jpeg"
        };
        Some((self.root.join(&entry.id).join(name), kind))
    }

    /// Delete the content of statements older than `days`, if given, and of recordings
    /// that were never sealed. Returns how many statements were deleted.
    pub fn purge(&self, days: Option<u64>) -> Result<usize> {
        let _lock = self.lock()?;
        let (entries, problem) = self.chain();
        if let Some(problem) = problem {
            user(format!("{problem} Nothing was deleted."))?;
        }
        let known = |id: &str| entries.iter().any(|e| e.id == id);
        let sealed: Vec<String> = self.sealed().into_iter().map(|e| e.id).collect();
        let today = Local::now().date_naive();
        let mut deleted = 0;
        for item in fs::read_dir(&self.root)? {
            let id = item?.file_name().to_string_lossy().into_owned();
            let Some(date) = is_id(&id)
                .then(|| NaiveDate::parse_from_str(&id[..8], "%Y%m%d").ok())
                .flatten()
            else {
                continue;
            };
            let older = |days: u64| {
                today
                    .checked_sub_days(Days::new(days))
                    .is_some_and(|d| date < d)
            };
            if sealed.contains(&id) {
                if let Some(days) = days.filter(|&d| older(d)) {
                    let mut body = Map::new();
                    body.insert("event".into(), json!("purged"));
                    body.insert("id".into(), json!(id));
                    body.insert("retention_days".into(), json!(days));
                    self.append(body)?;
                    fs::remove_dir_all(self.root.join(&id))?;
                    deleted += 1;
                }
            } else if known(&id) || older(DRAFT_DAYS) {
                // Purged before but not fully deleted, or never sealed
                fs::remove_dir_all(self.root.join(&id))?;
            }
        }
        Ok(deleted)
    }
}

/// Parse a ledger line if it is exactly what this program wrote after `prev`.
fn check_line(line: &str, seq: u64, prev: &str) -> Option<Entry> {
    let mut value: Value = serde_json::from_str(line).ok()?;
    let written: String = value.to_string();
    if written.as_str() != line {
        return None; // for example a repeated key
    }
    let entry: Entry = serde_json::from_value(value.clone()).ok()?;
    let body = value.as_object_mut()?;
    body.remove("hash");
    let ok = entry.seq == seq
        && body.get("prev")?.as_str()? == prev
        && matches!(entry.event.as_str(), "sealed" | "purged")
        && is_id(&entry.id)
        && entry
            .files
            .keys()
            .all(|k| FILES.contains(&k.as_str()) || photo_number(k).is_some())
        && sha(value.to_string().as_bytes()) == entry.hash;
    ok.then_some(entry)
}

/// The photos in a statement's folder: name and number.
fn photo_files(folder: &Path) -> std::io::Result<Vec<(String, usize)>> {
    let mut found = Vec::new();
    for item in fs::read_dir(folder)? {
        let name = item?.file_name().to_string_lossy().into_owned();
        if let Some(n) = photo_number(&name) {
            found.push((name, n));
        }
    }
    Ok(found)
}

fn file_hash(path: &Path) -> std::io::Result<String> {
    let mut f = File::open(path)?;
    let mut hash = Sha256::new();
    let mut block = [0; 65536];
    loop {
        let n = f.read(&mut block)?;
        if n == 0 {
            return Ok(hex(&hash.finalize()));
        }
        hash.update(&block[..n]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (tempfile::TempDir, Store) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("data")).unwrap();
        (dir, store)
    }

    fn draft(s: &Store, text: &str) -> String {
        let (id, _) = s.create(b"voice").unwrap();
        let t = Transcript {
            text: text.into(),
            ..Default::default()
        };
        s.transcribed(&id, &t, 3.0, "demo", "en").unwrap();
        id
    }

    fn sealed(s: &Store, text: &str) -> String {
        let id = draft(s, text);
        s.seal(&id, text, "A", "B", 0).unwrap();
        id
    }

    #[test]
    fn seals_once_and_reads_back() {
        let (_dir, s) = store();
        let id = sealed(&s, "The sling was not inspected. गिर गया");
        assert!(s.verify().is_empty());
        assert_eq!(
            s.load(&id).unwrap().corrected,
            "The sling was not inspected. गिर गया"
        );
        assert!(s.seal(&id, "x", "A", "B", 0).is_err());
        assert!(s.seal("20260101-00000000", "x", "A", "B", 0).is_err());
        assert!(s.seal("../../etc", "x", "A", "B", 0).is_err());
        assert_eq!(s.head().0, 1);
    }

    #[test]
    fn photos_are_sealed_with_the_statement() {
        let (_dir, s) = store();
        let (jpg, png) = (b"\xff\xd8\xff one", b"\x89PNG\r\n\x1a\n two");
        let id = draft(&s, "x");
        s.add_photo(&id, 1, png).unwrap();
        s.add_photo(&id, 1, jpg).unwrap(); // sent again, now as another type
        assert!(s.seal(&id, "x", "A", "B", 2).is_err(), "photo 2 is missing");
        s.add_photo(&id, 2, png).unwrap();
        s.add_photo(&id, 3, jpg).unwrap(); // and then taken off
        for (n, data) in [(0, &jpg[..]), (MAX_PHOTOS + 1, jpg), (3, b"GIF89a")] {
            assert!(s.add_photo(&id, n, data).is_err());
        }
        s.seal(&id, "x", "A", "B", 2).unwrap();
        assert!(s.verify().is_empty());
        let entry = s.sealed().remove(0);
        assert_eq!(entry.photos(), ["photo-1.jpg", "photo-2.png"]);
        assert!(!s.root.join(&id).join("photo-3.jpg").exists());
        assert!(s.add_photo(&id, 1, jpg).is_err(), "changed after sealing");
        assert!(s.photo(&entry, 3).is_none());
        let (path, kind) = s.photo(&entry, 2).unwrap();
        assert_eq!((fs::read(&path).unwrap(), kind), (png.into(), "image/png"));
        fs::write(path, jpg).unwrap();
        assert_eq!(s.verify().len(), 1);
    }

    #[test]
    fn every_changed_file_is_found() {
        let (_dir, s) = store();
        for id in [sealed(&s, "one"), sealed(&s, "two")] {
            for name in FILES {
                let path = s.root.join(&id).join(name);
                let old = fs::read(&path).unwrap();
                let mut bad = old.clone();
                *bad.last_mut().unwrap() ^= 1;
                fs::write(&path, bad).unwrap();
                assert_eq!(s.verify().len(), 1);
                assert_eq!(s.verify_one(&id).len(), 1);
                fs::remove_file(&path).unwrap();
                assert_eq!(s.verify().len(), 1);
                fs::write(&path, old).unwrap();
            }
        }
        assert!(s.verify().is_empty());
    }

    #[test]
    fn every_changed_ledger_byte_is_found() {
        let (_dir, s) = store();
        for t in ["one", "two", "three"] {
            sealed(&s, t);
        }
        let good = fs::read_to_string(s.ledger()).unwrap();
        for i in 0..good.len() - 1 {
            let mut bad = good.clone().into_bytes();
            bad[i] = if bad[i] == b'a' { b'b' } else { b'a' };
            fs::write(s.ledger(), bad).unwrap();
            assert!(!s.verify().is_empty(), "byte {i}");
        }
        let l: Vec<&str> = good.lines().collect();
        for bad in [
            vec![l[1], l[2]],
            vec![l[0], l[2]],
            vec![l[1], l[0], l[2]],
            vec![l[0], l[1], l[2], l[2]],
            vec![l[0], l[1], l[2], "{}"],
        ] {
            fs::write(s.ledger(), bad.join("\n") + "\n").unwrap();
            assert!(!s.verify().is_empty());
            let id = draft(&s, "x");
            assert!(
                s.seal(&id, "x", "A", "B", 0).is_err(),
                "sealed on a broken chain"
            );
            s.discard(&id);
        }
        // Removing the newest entries shows only against a copy of the head
        fs::write(s.ledger(), good.clone()).unwrap();
        let head = s.head();
        fs::write(s.ledger(), l[..2].join("\n") + "\n").unwrap();
        assert_ne!(s.head(), head);
    }

    #[test]
    fn a_power_cut_does_not_block_sealing() {
        let (dir, s) = store();
        sealed(&s, "one");
        let good = fs::read(s.ledger()).unwrap();
        for cut in [1, 20, good.len() - 1] {
            let mut torn = good.clone();
            torn.extend(&good[..cut]);
            fs::write(s.ledger(), torn).unwrap();
            let s = Store::open(&dir.path().join("data")).unwrap();
            assert_eq!(fs::read(s.ledger()).unwrap(), good);
            assert!(s.verify().is_empty());
        }
        sealed(&s, "two");
        assert!(s.verify().is_empty());
    }

    #[test]
    fn old_statements_are_deleted_and_the_chain_still_verifies() {
        let (_dir, s) = store();
        // Make one that is 61 days old
        let new = draft(&s, "old");
        let day = Local::now().date_naive() - Days::new(61);
        let old = format!("{}{}", day.format("%Y%m%d"), &new[8..]);
        fs::rename(s.root.join(&new), s.root.join(&old)).unwrap();
        s.seal(&old, "old", "A", "B", 0).unwrap();
        let keep = sealed(&s, "keep");
        let (forgotten, waiting) = (draft(&s, "forgotten"), draft(&s, "waiting"));
        let forgotten_old = format!("{}{}", day.format("%Y%m%d"), &forgotten[8..]);
        fs::rename(s.root.join(forgotten), s.root.join(&forgotten_old)).unwrap();

        assert_eq!(s.purge(None).unwrap(), 0);
        assert!(s.root.join(&old).exists());
        assert!(!s.root.join(&forgotten_old).exists());
        assert_eq!(s.purge(Some(60)).unwrap(), 1);
        assert!(!s.root.join(&old).exists());
        assert!(s.root.join(&waiting).exists());
        assert!(s.verify().is_empty());
        assert_eq!(
            s.sealed().iter().map(|e| e.id.as_str()).collect::<Vec<_>>(),
            [keep]
        );
        // A deleted statement can't be sealed again under its old number
        fs::create_dir(s.root.join(&old)).unwrap();
        assert!(s.seal(&old, "x", "A", "B", 0).is_err());
        assert_eq!(s.purge(Some(60)).unwrap(), 0);
        assert!(!s.root.join(&old).exists());
    }
}
