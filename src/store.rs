//! Statements on disk, and their evidence.
//!
//! The words are events in Vesdb, in the folder `vesdb`: an append-only log with a
//! signed Merkle tree. Each statement also has a folder for its large files, the voice
//! and the photos, and the log holds their SHA-256. Deleting old content erases the
//! words in the log and the files, while every signature stays valid.
//!
//! A power cut can leave only the first events of a statement in the log. So the event
//! `statement-sealed` comes last, and only that one makes a statement count. See
//! `proofs/sealing.lean`.

use crate::audio::{UserError, user};
use crate::ledger;
use crate::models::{LANGUAGE, hex};
use crate::text::{Group, Word, icam_draft};
use crate::worker::Transcript;
use anyhow::{Context, Result, bail};
use chrono::{Days, Local, NaiveDate, SecondsFormat};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};
use vesdb_core::crypto::HybridKey;
use vesdb_core::encoding::commitment;
use vesdb_store::{Candidate, ReadOptions, StoreConfig, StoreError};

const DRAFT: &str = "draft.json";
const OLD_LEDGER: &str = "ledger.jsonl";
/// Photos of one statement, at most.
pub const MAX_PHOTOS: usize = 10;
/// Spoken notes on the photos of one statement, at most.
pub const MAX_NOTES: usize = 20;
/// Recordings that were never sealed are deleted after this many days.
const DRAFT_DAYS: u64 = 7;

// The types of the events, in the order of a statement. Vesdb accepts 64 KB in one.
const TRANSCRIBED: &str = "ai.innoura.voice-note.text-transcribed";
const CORRECTED: &str = "ai.innoura.voice-note.text-corrected";
const TIMED: &str = "ai.innoura.voice-note.words-timed";
const MARKED: &str = "ai.innoura.voice-note.photo-marked";
const SEALED: &str = "ai.innoura.voice-note.statement-sealed";
/// About statements from before Vesdb.
const PURGED: &str = "ai.innoura.voice-note.statement-purged";
const IMPORTED: &str = "ai.innoura.voice-note.ledger-imported";
const PIECE: usize = 30_000;
const WORDS: usize = 300;

/// What is known before the statement is sealed.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Draft {
    pub seconds: f64,
    pub model: String,
    pub words: Vec<Word>,
    pub notices: Vec<String>,
    #[serde(default)]
    pub raw: String,
}

/// The data of the event `statement-sealed`.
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
    /// SHA-256 of each file in the statement's folder.
    #[serde(default)]
    pub files: BTreeMap<String, String>,
    /// How many events before this one belong to the statement.
    #[serde(default)]
    pub parts: u64,
    /// The hash in the ledger that was used before Vesdb.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_ledger_hash: Option<String>,
}

/// A rectangle on a photo, as parts of its width and height, seen upright.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Area {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Area {
    pub fn is_valid(&self) -> bool {
        let inside = |start: f64, size: f64| start >= 0.0 && size > 0.0 && start + size <= 1.0001;
        inside(self.x, self.width) && inside(self.y, self.height)
    }
}

/// What someone said about a part of a photo. Its voice is in the file `note-1.wav`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Note {
    pub photo: usize,
    #[serde(flatten)]
    pub area: Area,
    pub raw: String,
    pub corrected: String,
    pub seconds: f64,
    pub model: String,
}

/// A note on its way to be sealed. `draft` is the number of its recording.
#[derive(Debug, Deserialize)]
pub struct NewNote {
    pub draft: String,
    pub photo: usize,
    #[serde(flatten)]
    pub area: Area,
    pub text: String,
}

/// What a person confirms when sealing.
pub struct Sealing<'a> {
    pub corrected: &'a str,
    pub speaker: &'a str,
    pub reviewer: &'a str,
    /// The photos 1 to this number.
    pub photos: usize,
    pub notes: &'a [NewNote],
}

pub struct Statement {
    pub record: Record,
    pub raw: String,
    pub corrected: String,
    /// The machine's words with their times, to find a passage in the recording.
    pub words: Vec<Word>,
    pub notes: Vec<Note>,
}

impl Statement {
    /// The text and then the notes, each with the place where it starts if all of them
    /// were one text. Search counts like this.
    pub fn texts(&self) -> Vec<(usize, &str)> {
        let mut at = 0;
        std::iter::once(self.corrected.as_str())
            .chain(self.notes.iter().map(|n| n.corrected.as_str()))
            .map(|text| {
                let start = at;
                at += text.len() + 1;
                (start, text)
            })
            .collect()
    }
}

/// A sealed statement whose content is still here.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub id: String,
    pub time: String,
    pub files: BTreeMap<String, String>,
    /// Hash of its last event in the log.
    pub hash: String,
    event: u64,
    parts: u64,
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

pub fn is_id(id: &str) -> bool {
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

fn sync(path: &Path) -> std::io::Result<()> {
    File::open(path)?.sync_all()
}

/// Make the data folder, readable by this user only.
pub fn make_folder(root: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::create_dir_all(root).with_context(|| format!("can't create {}", root.display()))?;
    fs::set_permissions(root, fs::Permissions::from_mode(0o700))
        .with_context(|| format!("{} belongs to someone else", root.display()))
}

fn now() -> u64 {
    let t = SystemTime::now().duration_since(UNIX_EPOCH);
    t.map_or(0, |t| u64::try_from(t.as_nanos()).unwrap_or(u64::MAX))
}

fn subject(id: &str) -> String {
    format!("/statements/{id}")
}

/// Cut a long text where characters end.
fn pieces(mut text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    loop {
        let (piece, rest) = text.split_at(text.floor_char_boundary(PIECE));
        out.push(piece);
        text = rest;
        if text.is_empty() {
            return out;
        }
    }
}

/// The log, and what is read from it often.
struct Log {
    /// None if it can't be opened.
    db: Option<vesdb_store::Store>,
    /// Why nothing can be sealed, if so.
    problem: Option<String>,
    /// Oldest first.
    sealed: Vec<Entry>,
    /// Statements whose content was deleted.
    gone: HashSet<String>,
}

pub struct Store {
    root: PathBuf,
    log: Mutex<Log>,
    /// Set if this is a copy, because a server has the log open.
    _copy: Option<Copy>,
}

/// A copy of the log for reading. It holds words, so it goes when it is dropped.
struct Copy(PathBuf);

impl Drop for Copy {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Copy {
    /// The log can grow meanwhile. An event is only complete with its content and its
    /// receipt, so they are copied after it, and Vesdb leaves out what is too new.
    fn new(root: &Path) -> Result<Self> {
        let copy = Self(root.join(format!("copy-{}", random_hex(4))));
        fs::create_dir(&copy.0)?;
        for name in [
            "events.log",
            "payloads.log",
            "receipts.log",
            "checkpoints.log",
        ] {
            fs::copy(root.join("vesdb").join(name), copy.0.join(name))
                .with_context(|| format!("can't copy {name}"))?;
        }
        Ok(copy)
    }
}

/// The key that signs the log. It is made with the log, and never again.
fn key(root: &Path) -> Result<HybridKey> {
    let path = root.join("vesdb.key");
    let public = root.join("vesdb.key.pub");
    let new = fs::metadata(root.join("vesdb/events.log")).map_or(true, |m| m.len() == 0);
    if new && HybridKey::load(&path).is_err() {
        for old in [&path, &public] {
            if old.exists() {
                fs::remove_file(old)?; // a power cut while it was made
            }
        }
        HybridKey::generate_files(&format!("voice-note-{}", random_hex(4)), &path)?;
        for file in [&path, &public, &root.to_path_buf()] {
            sync(file)?;
        }
    }
    HybridKey::load(&path).with_context(|| format!("can't read {}", path.display()))
}

fn open_db(root: &Path, folder: &Path) -> Result<Result<vesdb_store::Store, StoreError>> {
    let key = key(root)?;
    let name = key.name().to_string();
    Ok(vesdb_store::Store::open(StoreConfig {
        dir: folder.into(),
        origin: format!("{name}/log"),
        system_source: format!("urn:voice-note:{name}"),
        // No event gets a hash that someone could use to guess deleted words
        pii_types: [
            TRANSCRIBED,
            CORRECTED,
            TIMED,
            MARKED,
            SEALED,
            PURGED,
            IMPORTED,
        ]
        .map(String::from)
        .into(),
        key,
    }))
}

impl Log {
    /// Open the log and check all of it. Only a log that someone else has open is an
    /// error: with a damaged one the server still runs, and says so.
    fn open(root: &Path, folder: &Path) -> Result<Self> {
        let mut log = Self {
            db: None,
            problem: None,
            sealed: Vec::new(),
            gone: HashSet::new(),
        };
        let opened = open_db(root, folder);
        match opened {
            Ok(Err(StoreError::Locked)) => return Err(StoreError::Locked.into()),
            Ok(Ok(db)) => {
                log.problem = check_log(&db).into_iter().next();
                log.db = Some(db);
                if let Err(e) = log.read_all() {
                    log.problem = Some(format!("The log can't be read: {e:#}."));
                }
            }
            Ok(Err(e)) => log.problem = Some(format!("The log can't be opened: {e}.")),
            Err(e) => log.problem = Some(format!("The log can't be opened: {e:#}.")),
        }
        Ok(log)
    }

    fn read_all(&mut self) -> Result<()> {
        let db = self.db.as_ref().context("no log")?;
        for n in 0..db.len() {
            let meta = db.meta(n).context("an event is missing")?;
            let Some(id) = meta.subject.strip_prefix("/statements/") else {
                continue;
            };
            if meta.ty == PURGED {
                self.gone.insert(id.into());
            } else if meta.ty == SEALED {
                let event = db.event(n)?;
                match event.payload {
                    None => {
                        self.gone.insert(id.into());
                    }
                    Some((_, data)) => {
                        let record: Record = serde_json::from_str(&data)?;
                        self.sealed.push(entry(record, n, hex(&event.meta.leaf())));
                    }
                }
            }
        }
        Ok(())
    }

    fn writable(&mut self) -> Result<&mut vesdb_store::Store> {
        if let Some(problem) = &self.problem {
            user(format!(
                "{problem} Nothing can be sealed until this is looked into."
            ))?;
        }
        self.db.as_mut().context("no log")
    }

    fn knows(&self, id: &str) -> bool {
        self.gone.contains(id) || self.sealed.iter().any(|e| e.id == id)
    }
}

fn entry(record: Record, event: u64, hash: String) -> Entry {
    Entry {
        id: record.id,
        time: record.sealed_at,
        files: record.files,
        hash,
        event,
        parts: record.parts,
    }
}

fn check_log(db: &vesdb_store::Store) -> Vec<String> {
    match db.verify() {
        Ok(findings) => findings
            .into_iter()
            .map(|f| format!("The log was changed: {}.", f.description))
            .collect(),
        Err(e) => vec![format!("The log can't be read: {e}.")],
    }
}

fn event(db: &vesdb_store::Store, id: &str, ty: &str, data: &impl Serialize) -> Result<Candidate> {
    Ok(Candidate {
        source: db.system_source().into(),
        subject: subject(id),
        ty: ty.into(),
        data: serde_json::to_string(data)?,
        traceparent: None,
        tracestate: None,
    })
}

impl Store {
    /// For the server, and for commands that change something.
    pub fn open(root: &Path) -> Result<Self> {
        make_folder(root)?;
        // Copies that a killed command left behind
        for item in fs::read_dir(root)? {
            let item = item?;
            if item.file_name().to_string_lossy().starts_with("copy-") {
                fs::remove_dir_all(item.path())?;
            }
        }
        let store = Self {
            root: root.into(),
            log: Mutex::new(Log::open(root, &root.join("vesdb"))?),
            _copy: None,
        };
        let mut log = store.log();
        if log.problem.is_none() {
            store.import_ledger(&mut log)?;
            if log.problem.is_none() {
                store.erase_unfinished(&mut log)?;
            }
        }
        drop(log);
        Ok(store)
    }

    /// Only to read. Works while a server runs.
    pub fn read(root: &Path) -> Result<Self> {
        match Self::open(root) {
            Err(e) if matches!(e.downcast_ref(), Some(StoreError::Locked)) => Self::copy(root),
            other => other,
        }
    }

    fn copy(root: &Path) -> Result<Self> {
        let copy = Copy::new(root)?;
        Ok(Self {
            root: root.into(),
            log: Mutex::new(Log::open(root, &copy.0)?),
            _copy: Some(copy),
        })
    }

    fn log(&self) -> MutexGuard<'_, Log> {
        self.log.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn folder(&self, id: &str) -> Result<PathBuf> {
        if !is_id(id) {
            user("Unknown statement.")?;
        }
        Ok(self.root.join(id))
    }

    /// Write the events of one statement: `parts`, and then the record that seals it.
    fn write(
        &self,
        log: &mut Log,
        mut record: Record,
        parts: Vec<(&str, Value)>,
    ) -> Result<String> {
        record.parts = parts.len() as u64;
        let db = log.writable()?;
        let mut events = Vec::new();
        for (ty, data) in &parts {
            events.push(event(db, &record.id, ty, data)?);
        }
        events.push(event(db, &record.id, SEALED, &record)?);
        match db.write(now(), events, &[]) {
            Ok((written, _)) => {
                let last = written.last().context("nothing was written")?;
                let hash = hex(&last.leaf());
                log.sealed.push(entry(record, last.id, hash.clone()));
                Ok(hash)
            }
            Err(e @ (StoreError::Failed(_) | StoreError::Io(_))) => {
                // Such as a full disk. Vesdb then refuses to go on until it is opened
                // again, which also shows whether the events were kept after all
                log.db = None;
                *log = Log::open(&self.root, &self.root.join("vesdb"))?;
                match log.sealed.iter().find(|e| e.id == record.id) {
                    Some(kept) => Ok(kept.hash.clone()),
                    None => Err(e.into()),
                }
            }
            Err(e) => Err(e.into()),
        }
    }

    /// Move statements from before Vesdb into it, once. Their files stay as they are,
    /// with the hashes from the old ledger, so an old change still shows.
    fn import_ledger(&self, log: &mut Log) -> Result<()> {
        let Ok(old) = fs::read_to_string(self.root.join(OLD_LEDGER)) else {
            return Ok(());
        };
        let db = log.writable()?;
        if (0..db.len()).any(|n| db.meta(n).is_some_and(|m| m.ty == IMPORTED)) {
            return Ok(());
        }
        let lines = match ledger::read(&old) {
            Ok(lines) => lines,
            Err(problem) => {
                log.problem = Some(problem);
                return Ok(());
            }
        };
        let purged: HashSet<&str> = lines
            .iter()
            .filter(|l| l.event == "purged")
            .map(|l| l.id.as_str())
            .collect();
        for line in lines.iter().filter(|l| l.event == "sealed") {
            if log.knows(&line.id) {
                continue; // moved before a power cut
            }
            if purged.contains(line.id.as_str()) {
                let db = log.writable()?;
                let e = event(db, &line.id, PURGED, &json!({ "sealed": line.time }))?;
                db.write(now(), vec![e], &[])?;
                log.gone.insert(line.id.clone());
                continue;
            }
            let text =
                |name| fs::read_to_string(self.root.join(&line.id).join(name)).unwrap_or_default();
            let json = text("record.json");
            let words: Value = serde_json::from_str(&json).unwrap_or_default();
            let words: Vec<Word> =
                serde_json::from_value(words["words"].clone()).unwrap_or_default();
            // If it can't be read, the check of its files says so
            let mut record: Record = serde_json::from_str(&json).unwrap_or_else(|_| Record {
                id: String::new(),
                speaker: "Content damaged".into(),
                reviewer: String::new(),
                sealed_at: line.time.clone(),
                seconds: 0.0,
                model: String::new(),
                language: LANGUAGE.into(),
                recording_consent: true,
                notices: Vec::new(),
                icam_draft: Vec::new(),
                files: BTreeMap::new(),
                parts: 0,
                old_ledger_hash: None,
            });
            record.id.clone_from(&line.id);
            record.files.clone_from(&line.files);
            record.old_ledger_hash = Some(line.hash.clone());
            let parts = parts(&text("raw.txt"), &text("corrected.txt"), &words, &[]);
            self.write(log, record, parts)?;
        }
        let db = log.writable()?;
        let mut done = event(
            db,
            "x",
            IMPORTED,
            &json!({ "entries": lines.len(), "head": lines.last().map(|l| &l.hash) }),
        )?;
        done.subject = "/ledger".into();
        db.write(now(), vec![done], &[])?;
        println!("Moved {} old ledger entries to Vesdb", lines.len());
        Ok(())
    }

    /// Erase words that a power cut left in the log without their last event. They
    /// belong to a statement that was never reported as sealed.
    fn erase_unfinished(&self, log: &mut Log) -> Result<()> {
        let mut whole: HashSet<u64> = HashSet::new();
        for e in &log.sealed {
            whole.extend(e.event - e.parts..=e.event);
        }
        let db = log.writable()?;
        let mut left = Vec::new();
        for n in 0..db.len() {
            let meta = db.meta(n).context("an event is missing")?;
            if meta.subject.starts_with("/statements/")
                && meta.ty != PURGED
                && !whole.contains(&n)
                && db.event(n)?.payload.is_some()
            {
                left.push(n);
            }
        }
        if !left.is_empty() {
            db.redact(now(), &left, "not finished")?;
        }
        Ok(())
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

    pub fn transcribed(&self, id: &str, t: &Transcript, seconds: f64, model: &str) -> Result<()> {
        let draft = Draft {
            seconds: (seconds * 10.0).round() / 10.0,
            model: model.into(),
            words: t.words.clone(),
            notices: t.notices.clone(),
            raw: t.text.clone(),
        };
        write_safely(&self.folder(id)?.join(DRAFT), &serde_json::to_vec(&draft)?)?;
        Ok(())
    }

    pub fn draft(&self, id: &str) -> Result<Draft> {
        let folder = self.folder(id)?;
        let data = fs::read(folder.join(DRAFT))
            .map_err(|_| UserError("This statement is not waiting to be sealed.".into()))?;
        let mut draft: Draft = serde_json::from_slice(&data)?;
        if let Ok(raw) = fs::read_to_string(folder.join("raw.txt")) {
            draft.raw = raw; // recorded before an update to this version
        }
        Ok(draft)
    }

    /// The folder and draft of a statement that can still change.
    fn unsealed(&self, log: &Log, id: &str) -> Result<(PathBuf, Draft)> {
        let folder = self.folder(id)?;
        if log.knows(id) {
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
        let log = self.log();
        let (folder, _) = self.unsealed(&log, id)?;
        for (name, number) in photo_files(&folder)? {
            if number == n {
                fs::remove_file(folder.join(name))?;
            }
        }
        write_safely(&folder.join(format!("photo-{n}.{kind}")), data)?;
        Ok(())
    }

    /// Seal the statement. Returns the hash of its last event. If this fails, it can be
    /// tried again.
    pub fn seal(&self, id: &str, s: &Sealing) -> Result<String> {
        let mut log = self.log();
        log.writable()?;
        let (folder, draft) = self.unsealed(&log, id)?;
        let mut names = vec!["audio.wav".to_string()];
        for (name, number) in photo_files(&folder)? {
            if number <= s.photos {
                names.push(name);
            } else {
                fs::remove_file(folder.join(name))?; // taken off the statement again
            }
        }
        if names.len() != 1 + s.photos {
            user("A photo is missing. Try again.")?;
        }
        if s.notes.len() > MAX_NOTES {
            user(format!("A statement can have {MAX_NOTES} photo notes."))?;
        }
        let mut notes = Vec::new();
        let mut used = HashSet::from([id]);
        for (i, n) in s.notes.iter().enumerate() {
            if !(1..=s.photos).contains(&n.photo) || !n.area.is_valid() {
                user("A photo note does not belong to a photo.")?;
            }
            if !used.insert(&n.draft) {
                user("Two photo notes have the same recording.")?;
            }
            let (from, spoken) = self.unsealed(&log, &n.draft)?;
            let name = format!("note-{}.wav", i + 1);
            write_safely(&folder.join(&name), &fs::read(from.join("audio.wav"))?)?;
            names.push(name);
            notes.push(Note {
                photo: n.photo,
                area: n.area,
                raw: spoken.raw,
                corrected: n.text.trim().into(),
                seconds: spoken.seconds,
                model: spoken.model,
            });
        }
        let mut files = BTreeMap::new();
        for name in names {
            let hash = file_hash(&folder.join(&name))?;
            files.insert(name, hash);
        }
        // The files must be there before the log says so
        sync(&folder)?;
        sync(&self.root)?;
        let record = Record {
            id: id.into(),
            speaker: s.speaker.into(),
            reviewer: s.reviewer.into(),
            sealed_at: Local::now().to_rfc3339_opts(SecondsFormat::Secs, false),
            seconds: draft.seconds,
            model: draft.model,
            language: LANGUAGE.into(),
            recording_consent: true,
            notices: draft.notices,
            icam_draft: icam_draft(s.corrected),
            files,
            parts: 0,
            old_ledger_hash: None,
        };
        let parts = parts(&draft.raw, s.corrected, &draft.words, &notes);
        let hash = self.write(&mut log, record, parts)?;
        let _ = fs::remove_file(folder.join(DRAFT));
        let _ = fs::remove_file(folder.join("raw.txt"));
        for n in s.notes {
            self.discard(&n.draft);
        }
        Ok(hash)
    }

    /// Check the words of a statement in the log, and its files.
    fn check(&self, entry: &Entry) -> Vec<String> {
        let mut problems = Vec::new();
        {
            let log = self.log();
            for n in entry.event - entry.parts..=entry.event {
                let same = log
                    .db
                    .as_ref()
                    .and_then(|db| db.event(n).ok())
                    .and_then(|e| Some((e.payload?, e.meta.commit)))
                    .is_some_and(|((salt, data), commit)| {
                        commitment(&salt, data.as_bytes()) == commit
                    });
                if !same {
                    problems.push(format!("{}: its text was changed after sealing.", entry.id));
                    break;
                }
            }
        }
        for (name, hash) in &entry.files {
            match file_hash(&self.root.join(&entry.id).join(name)) {
                Ok(h) if h == *hash => {}
                Ok(_) => problems.push(format!("{}: {name} was changed after sealing.", entry.id)),
                Err(_) => problems.push(format!("{}: {name} is missing.", entry.id)),
            }
        }
        problems
    }

    /// Why nothing can be sealed, if so. Fast.
    pub fn problem(&self) -> Option<String> {
        self.log().problem.clone()
    }

    /// Check every signature, every word and every file. Reads everything again from
    /// the disk, without holding up the sealing.
    pub fn verify(&self) -> Vec<String> {
        let mut problems: Vec<String> = self.problem().into_iter().collect();
        if self._copy.is_none() && problems.is_empty() {
            problems.extend(
                self.verify_disk()
                    .unwrap_or_else(|e| vec![format!("The log can't be checked: {e:#}.")]),
            );
        }
        for entry in self.sealed() {
            let found = self.check(&entry);
            // It may have been deleted by retention in the meantime
            if !found.is_empty() && self.sealed().contains(&entry) {
                problems.extend(found);
            }
        }
        problems
    }

    /// The log on disk must be sound, and continue the one in memory.
    fn verify_disk(&self) -> Result<Vec<String>> {
        let (size, root) = self.head();
        let copy = Copy::new(&self.root)?;
        let db = match open_db(&self.root, &copy.0)? {
            Ok(db) => db,
            Err(e) => return Ok(vec![format!("The log can't be opened: {e}.")]),
        };
        let mut problems = check_log(&db);
        if db.len() < size || hex(&db.tree().root_at(size)) != root {
            problems.push("The log on disk is not the one that this server wrote.".into());
        }
        Ok(problems)
    }

    pub fn verify_one(&self, id: &str) -> Vec<String> {
        let mut problems: Vec<String> = self.problem().into_iter().collect();
        for entry in self.sealed().iter().filter(|e| e.id == id) {
            problems.extend(self.check(entry));
        }
        problems
    }

    /// The number of events, and the root of the Merkle tree over all of them.
    pub fn head(&self) -> (u64, String) {
        let log = self.log();
        log.db.as_ref().map_or((0, String::new()), |db| {
            (db.len(), hex(&db.tree().root_at(db.len())))
        })
    }

    /// Sealed statements whose content is still here, newest first.
    pub fn sealed(&self) -> Vec<Entry> {
        self.log().sealed.iter().rev().cloned().collect()
    }

    pub fn load(&self, id: &str) -> Result<Statement> {
        let log = self.log();
        let read = || -> Result<Statement> {
            let entry = log.sealed.iter().find(|e| e.id == id).context("unknown")?;
            let db = log.db.as_ref().context("no log")?;
            let get = |n| -> Result<(String, String)> {
                let e = db.event(n)?;
                Ok((e.meta.ty, e.payload.context("deleted")?.1))
            };
            let mut s = Statement {
                record: serde_json::from_str(&get(entry.event)?.1)?,
                raw: String::new(),
                corrected: String::new(),
                words: Vec::new(),
                notes: Vec::new(),
            };
            for n in entry.event - entry.parts..entry.event {
                let (ty, data) = get(n)?;
                if ty == MARKED {
                    s.notes.push(serde_json::from_str(&data)?);
                    continue;
                }
                let mut data: Value = serde_json::from_str(&data)?;
                let text = data["text"].as_str().unwrap_or_default();
                match ty.as_str() {
                    TRANSCRIBED => s.raw += text,
                    CORRECTED => s.corrected += text,
                    TIMED => {
                        let words: Vec<Word> = serde_json::from_value(data["words"].take())?;
                        s.words.extend(words);
                    }
                    _ => bail!("unknown event {ty}"),
                }
            }
            Ok(s)
        };
        read().map_err(|_| UserError("This statement can't be read.".into()).into())
    }

    pub fn audio(&self, id: &str) -> Result<PathBuf> {
        Ok(self.folder(id)?.join("audio.wav"))
    }

    /// The voice of note `n` of a sealed statement.
    pub fn note(&self, entry: &Entry, n: usize) -> Option<PathBuf> {
        let name = format!("note-{n}.wav");
        entry
            .files
            .contains_key(&name)
            .then(|| self.root.join(&entry.id).join(name))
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
        let mut log = self.log();
        if let Some(problem) = &log.problem {
            user(format!("{problem} Nothing was deleted."))?;
        }
        let today = Local::now().date_naive();
        let older = |id: &str, days: u64| {
            let date = NaiveDate::parse_from_str(&id[..8], "%Y%m%d").ok();
            let limit = today.checked_sub_days(Days::new(days));
            date.zip(limit).is_some_and(|(date, limit)| date < limit)
        };
        let mut deleted = 0;
        if let Some(days) = days {
            let old: Vec<String> = log.sealed.iter().map(|e| e.id.clone()).collect();
            for id in old.iter().filter(|id| older(id, days)) {
                let db = log.writable()?;
                // In the order of the log, so the event that seals is erased last. If
                // the power fails before, the statement is still due for deletion
                let events = db.read_ids(&subject(id), &ReadOptions::default())?;
                db.redact(now(), &events, &format!("older than {days} days"))?;
                log.sealed.retain(|e| e.id != *id);
                log.gone.insert(id.clone());
                deleted += 1;
            }
        }
        for item in fs::read_dir(&self.root)? {
            let id = item?.file_name().to_string_lossy().into_owned();
            // Erased from the log, or never sealed
            if is_id(&id) && (log.gone.contains(&id) || (!log.knows(&id) && older(&id, DRAFT_DAYS)))
            {
                fs::remove_dir_all(self.root.join(&id))?;
            }
        }
        Ok(deleted)
    }
}

/// The events of a statement before the one that seals it.
fn parts(raw: &str, corrected: &str, words: &[Word], notes: &[Note]) -> Vec<(&'static str, Value)> {
    let text = |ty, text| {
        let events = pieces(text).into_iter();
        events.map(move |p| (ty, json!({ "text": p })))
    };
    text(TRANSCRIBED, raw)
        .chain(text(CORRECTED, corrected))
        .chain(words.chunks(WORDS).map(|w| (TIMED, json!({ "words": w }))))
        .chain(notes.iter().map(|n| (MARKED, json!(n))))
        .collect()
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
#[path = "store_tests.rs"]
mod tests;
