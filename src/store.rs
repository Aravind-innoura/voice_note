//! Statements on disk, and their evidence.
//!
//! The words are events in Vesdb, in the folder `vesdb`: an append-only log with a
//! signed Merkle tree. Each statement also has a folder for its large files, the voice
//! and the photos, and the log holds their SHA-256. Deleting old content erases the
//! words in the log and the files, while every signature stays valid.
//!
//! Until it is sealed, a statement is a draft: the same folder, with `page.json` for what
//! was typed and marked. So it is still there after a reload, a lost connection or a
//! restart. Only the person who began it can go on with it.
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

/// What makes a folder a draft.
const PAGE: &str = "page.json";
const OLD_LEDGER: &str = "ledger.jsonl";
/// Photos of one statement, at most.
pub const MAX_PHOTOS: usize = 10;
/// Spoken notes on the photos of one statement, at most.
pub const MAX_NOTES: usize = 20;
/// Drafts are deleted this many days after they were begun.
pub const DRAFT_DAYS: u64 = 7;

// The types of the events, in the order of a statement. Vesdb accepts 64 KB in one.
const TRANSCRIBED: &str = "ai.innoura.voice-note.text-transcribed";
const CORRECTED: &str = "ai.innoura.voice-note.text-corrected";
const TIMED: &str = "ai.innoura.voice-note.words-timed";
const MARKED: &str = "ai.innoura.voice-note.photo-marked";
const SEALED: &str = "ai.innoura.voice-note.statement-sealed";
/// About statements from before Vesdb.
const PURGED: &str = "ai.innoura.voice-note.statement-purged";
const IMPORTED: &str = "ai.innoura.voice-note.ledger-imported";
/// The files of the log, in the order to copy them while it can grow.
pub const LOG_FILES: [&str; 4] = [
    "events.log",
    "payloads.log",
    "receipts.log",
    "checkpoints.log",
];
const PIECE: usize = 30_000;
const WORDS: usize = 300;

/// The machine's text for one recording of a draft.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Spoken {
    /// SHA-256 of the recording it was made from.
    audio: String,
    pub seconds: f64,
    pub model: String,
    pub words: Vec<Word>,
    pub notices: Vec<String>,
    pub raw: String,
}

/// What a person typed and marked on the page.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Work {
    pub text: String,
    pub speaker: String,
    pub consent: bool,
    /// The numbers of the photos that belong to the statement.
    #[serde(default)]
    pub photos: Vec<usize>,
    #[serde(default)]
    pub notes: Vec<NewNote>,
}

impl Work {
    fn check(&self) -> Result<(), UserError> {
        // Five minutes of speech is about 5,000 bytes
        if self.text.len() > 20_000 || self.speaker.len() > 500 {
            user("The text is too long.")?;
        }
        let photos: HashSet<_> = self.photos.iter().collect();
        if photos.len() != self.photos.len()
            || !self.photos.iter().all(|n| (1..=MAX_PHOTOS).contains(n))
        {
            user("Unknown photo.")?;
        }
        if self.notes.len() > MAX_NOTES {
            user(format!("A statement can have {MAX_NOTES} photo notes."))?;
        }
        let mut used = HashSet::new();
        for n in &self.notes {
            if !photos.contains(&n.photo) || !n.area.is_valid() {
                user("A photo note does not belong to a photo.")?;
            }
            if !(1..=MAX_NOTES).contains(&n.recording) || !used.insert(n.recording) {
                user("Two photo notes have the same recording.")?;
            }
            if n.text.len() > 20_000 {
                user("A photo note is too long.")?;
            }
        }
        Ok(())
    }
}

/// A draft on disk, in `page.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Page {
    /// The login of the person who began it.
    owner: String,
    /// The browser page that has it open. An older one can't overwrite its work.
    writer: String,
    pub changed: String,
    pub work: Work,
}

/// A draft in the list of its owner.
pub struct Unfinished {
    pub id: String,
    pub changed: String,
    pub speaker: String,
    pub photos: usize,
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
    /// The login of the reviewer. None if the server asked for no login.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sealed_by: Option<String>,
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

/// A note in a draft. `recording` is the number of its voice.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewNote {
    pub recording: usize,
    pub photo: usize,
    #[serde(flatten)]
    pub area: Area,
    pub text: String,
}

/// Who confirms the text when sealing.
pub struct Reviewer<'a> {
    pub name: &'a str,
    /// None if the server asked for no login.
    pub login: Option<&'a str>,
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
    /// The login of the person who sealed it.
    pub by: Option<String>,
    event: u64,
    parts: u64,
}

impl Entry {
    /// The numbers of the photos. One that was taken off leaves a gap.
    pub fn photos(&self) -> Vec<usize> {
        let mut numbers: Vec<usize> = self.files.keys().filter_map(|k| photo_number(k)).collect();
        numbers.sort_unstable();
        numbers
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

/// The names of recording `n` of a draft and of its text. 0 is the statement, and the
/// others are photo notes.
fn recording_names(n: usize) -> Result<(String, String), UserError> {
    match n {
        0 => Ok(("audio.wav".into(), "audio.json".into())),
        1..=MAX_NOTES => Ok((format!("spoken-{n}.wav"), format!("spoken-{n}.json"))),
        _ => user("Unknown recording."),
    }
}

/// Make or replace a file that only this user can read.
pub fn private_file(path: &Path) -> std::io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut options = File::options();
    options.write(true).create(true).truncate(true).mode(0o600);
    options.open(path)
}

/// Replace a file so that after a power cut either the old or the new one is there.
pub fn replace_safely(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let part = path.with_extension("part");
    write_safely(&part, data)?;
    fs::rename(part, path)?;
    path.parent().map_or(Ok(()), |folder| {
        // Some network folders can't do this
        let _ = sync(folder);
        Ok(())
    })
}

/// Write a file so that it survives a power cut once this returns.
fn write_safely(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let mut f = private_file(path)?;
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
        for name in LOG_FILES {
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
        by: record.sealed_by,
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
                sealed_by: None,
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

    /// Begin a statement. `writer` is the browser page that it is open in.
    pub fn create(&self, owner: &str, writer: &str) -> Result<String> {
        let id = format!("{}-{}", Local::now().format("%Y%m%d"), random_hex(4));
        let folder = self.folder(&id)?;
        fs::create_dir(&folder)?;
        let page = Page {
            owner: owner.into(),
            writer: writer.into(),
            changed: Local::now().to_rfc3339_opts(SecondsFormat::Secs, false),
            work: Work::default(),
        };
        if let Err(e) = replace_safely(&folder.join(PAGE), &serde_json::to_vec(&page)?) {
            let _ = fs::remove_dir_all(folder);
            return Err(e.into());
        }
        Ok(id)
    }

    /// The folder and page of a statement that this person can still change.
    fn unsealed(&self, log: &Log, id: &str, owner: &str) -> Result<(PathBuf, Page)> {
        let folder = self.folder(id)?;
        if log.knows(id) {
            user("This statement is already sealed.")?;
        }
        let missing = || UserError("This statement is not waiting to be sealed.".into());
        let data = fs::read(folder.join(PAGE)).map_err(|_| missing())?;
        let page: Page = serde_json::from_slice(&data)?;
        if page.owner != owner {
            return Err(missing().into());
        }
        Ok((folder, page))
    }

    /// The unfinished statements of a person, the latest first.
    pub fn drafts(&self, owner: &str) -> Result<Vec<Unfinished>> {
        let log = self.log();
        let known: HashSet<&str> = log.sealed.iter().map(|e| e.id.as_str()).collect();
        let mut found = Vec::new();
        for item in fs::read_dir(&self.root)? {
            let id = item?.file_name().to_string_lossy().into_owned();
            if !is_id(&id) || known.contains(id.as_str()) {
                continue;
            }
            let Ok((folder, page)) = self.unsealed(&log, &id, owner) else {
                continue;
            };
            // Begun, but nothing arrived
            if page.work.photos.is_empty() && !folder.join("audio.wav").exists() {
                continue;
            }
            found.push(Unfinished {
                id,
                changed: page.changed,
                speaker: page.work.speaker,
                photos: page.work.photos.len(),
            });
        }
        found.sort_by(|a, b| b.changed.cmp(&a.changed));
        Ok(found)
    }

    /// Go on with a draft in another browser page.
    pub fn open_draft(&self, id: &str, owner: &str, writer: &str) -> Result<Page> {
        let log = self.log();
        let (folder, mut page) = self.unsealed(&log, id, owner)?;
        page.writer = writer.into();
        replace_safely(&folder.join(PAGE), &serde_json::to_vec(&page)?)?;
        Ok(page)
    }

    pub fn save(&self, id: &str, owner: &str, writer: &str, work: Work) -> Result<()> {
        work.check()?;
        let log = self.log();
        let (folder, mut page) = self.unsealed(&log, id, owner)?;
        check_writer(&page, writer)?;
        page.work = work;
        page.changed = Local::now().to_rfc3339_opts(SecondsFormat::Secs, false);
        replace_safely(&folder.join(PAGE), &serde_json::to_vec(&page)?)?;
        Ok(())
    }

    pub fn discard(&self, id: &str, owner: &str) -> Result<()> {
        let log = self.log();
        let (folder, _) = self.unsealed(&log, id, owner)?;
        fs::remove_dir_all(folder)?;
        Ok(())
    }

    /// Keep a recording. The text of an older one no longer fits.
    pub fn add_recording(&self, id: &str, owner: &str, n: usize, wav: &[u8]) -> Result<()> {
        let (audio, text) = recording_names(n)?;
        let log = self.log();
        let (folder, _) = self.unsealed(&log, id, owner)?;
        let _ = fs::remove_file(folder.join(text));
        replace_safely(&folder.join(audio), wav)?;
        Ok(())
    }

    /// A recording of a draft.
    pub fn recording(&self, id: &str, owner: &str, n: usize) -> Result<PathBuf> {
        let log = self.log();
        let (folder, _) = self.unsealed(&log, id, owner)?;
        let path = folder.join(recording_names(n)?.0);
        if !path.exists() {
            user("Unknown recording.")?;
        }
        Ok(path)
    }

    pub fn transcribed(
        &self,
        id: &str,
        owner: &str,
        n: usize,
        t: &Transcript,
        seconds: f64,
        (model, audio): (&str, &str),
    ) -> Result<()> {
        let spoken = Spoken {
            audio: audio.into(),
            seconds: (seconds * 10.0).round() / 10.0,
            model: model.into(),
            words: t.words.clone(),
            notices: t.notices.clone(),
            raw: t.text.clone(),
        };
        let log = self.log();
        let (folder, _) = self.unsealed(&log, id, owner)?;
        let path = folder.join(recording_names(n)?.1);
        replace_safely(&path, &serde_json::to_vec(&spoken)?)?;
        Ok(())
    }

    /// The machine's text for a recording of a draft, if it is there.
    pub fn spoken(&self, id: &str, owner: &str, n: usize) -> Result<Option<Spoken>> {
        let log = self.log();
        let (folder, _) = self.unsealed(&log, id, owner)?;
        read_spoken(&folder, n)
    }

    /// Keep photo `n` until the statement is sealed. The bytes stay as the camera made
    /// them. Sending it again replaces it, so that a tablet can safely try again.
    pub fn add_photo(&self, id: &str, owner: &str, n: usize, data: &[u8]) -> Result<()> {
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
        let (folder, _) = self.unsealed(&log, id, owner)?;
        let name = format!("photo-{n}.{kind}");
        replace_safely(&folder.join(&name), data)?;
        for (other, number) in photo_files(&folder)? {
            if number == n && other != name {
                fs::remove_file(folder.join(other))?;
            }
        }
        Ok(())
    }

    /// Photo `n` of a draft, and its media type.
    pub fn draft_photo(
        &self,
        id: &str,
        owner: &str,
        n: usize,
    ) -> Result<Option<(PathBuf, &'static str)>> {
        let log = self.log();
        let (folder, _) = self.unsealed(&log, id, owner)?;
        let found = photo_files(&folder)?.into_iter().find(|(_, k)| *k == n);
        Ok(found.map(|(name, _)| (folder.join(&name), media_type(&name))))
    }

    /// Seal the statement. Returns the hash of its last event. If this fails, it can be
    /// tried again.
    pub fn seal(
        &self,
        id: &str,
        (owner, writer): (&str, &str),
        w: &Work,
        reviewer: &Reviewer,
    ) -> Result<String> {
        w.check()?;
        let (text, speaker) = (w.text.trim(), w.speaker.trim());
        if text.is_empty() || speaker.is_empty() || reviewer.name.is_empty() {
            user("The statement, the speaker and the reviewer are all needed.")?;
        }
        if !w.consent {
            user("Confirm the checks before sealing.")?;
        }
        let mut log = self.log();
        log.writable()?;
        let (folder, page) = self.unsealed(&log, id, owner)?;
        check_writer(&page, writer)?;
        let mut names = Vec::new();
        for (name, number) in photo_files(&folder)? {
            if w.photos.contains(&number) {
                names.push(name);
            }
        }
        if names.len() != w.photos.len() {
            user("A photo is missing. Try again.")?;
        }
        let mut files = BTreeMap::new();
        for name in names {
            let hash = file_hash(&folder.join(&name))?;
            files.insert(name, hash);
        }
        // The text must come from exactly the recording that is sealed with it
        let mut take = |n: usize, name: String| -> Result<Spoken> {
            let no_text = || UserError("A recording has no text yet. Transcribe it first.".into());
            let spoken = read_spoken(&folder, n)?.ok_or_else(no_text)?;
            let source = folder.join(recording_names(n)?.0);
            let target = folder.join(&name);
            if source != target {
                write_safely(&target, &fs::read(&source)?)?;
            }
            if file_hash(&target)? != spoken.audio {
                return Err(no_text().into());
            }
            files.insert(name, spoken.audio.clone());
            Ok(spoken)
        };
        let main = take(0, "audio.wav".into())?;
        let mut notes = Vec::new();
        for (i, n) in w.notes.iter().enumerate() {
            if n.text.trim().is_empty() {
                user("A photo note is empty.")?;
            }
            let spoken = take(n.recording, format!("note-{}.wav", i + 1))?;
            notes.push(Note {
                photo: n.photo,
                area: n.area,
                raw: spoken.raw,
                corrected: n.text.trim().into(),
                seconds: spoken.seconds,
                model: spoken.model,
            });
        }
        // The files must be there before the log says so
        sync(&folder)?;
        sync(&self.root)?;
        let record = Record {
            id: id.into(),
            speaker: speaker.into(),
            reviewer: reviewer.name.into(),
            sealed_at: Local::now().to_rfc3339_opts(SecondsFormat::Secs, false),
            seconds: main.seconds,
            model: main.model,
            language: LANGUAGE.into(),
            recording_consent: true,
            notices: main.notices,
            icam_draft: icam_draft(text),
            files: files.clone(),
            parts: 0,
            sealed_by: reviewer.login.map(String::from),
            old_ledger_hash: None,
        };
        let parts = parts(&main.raw, text, &main.words, &notes);
        let hash = self.write(&mut log, record, parts)?;
        if let Err(e) = keep_only(&folder, &files) {
            eprintln!("Can't remove the rest of a draft: {e}"); // tried again every day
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
        Some((self.root.join(&entry.id).join(name), media_type(name)))
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The name of the key that signs the log. It tells one box from another.
    pub fn name(&self) -> Result<String> {
        Ok(key(&self.root)?.name().into())
    }

    /// A copy of the log as it is now, to read. Fails if it doesn't pass the check.
    pub fn snapshot(&self) -> Result<Self> {
        let copy = Self::copy(&self.root)?;
        match self.problem().or_else(|| copy.problem()) {
            Some(problem) => bail!("the evidence check failed. {problem}"),
            None => Ok(copy),
        }
    }

    /// Where the files of the log are.
    pub fn log_folder(&self) -> PathBuf {
        let copy = self._copy.as_ref();
        copy.map_or_else(|| self.root.join("vesdb"), |c| c.0.clone())
    }

    /// Compare the log with roots that were copied before, one on each line: the number
    /// of events, and the root at that time. A log that only grew continues all of them.
    pub fn check_roots(&self, roots: &str) -> Vec<String> {
        let log = self.log();
        let Some(db) = &log.db else {
            return vec!["The log can't be opened.".into()];
        };
        let mut problems = Vec::new();
        for line in roots.lines().filter(|l| !l.trim().is_empty()) {
            let mut parts = line.split_whitespace();
            let size = parts.next().and_then(|n| n.parse::<u64>().ok());
            let (Some(size), Some(root)) = (size, parts.next()) else {
                problems.push(format!("This is not a root: {line}."));
                continue;
            };
            if size > db.len() {
                problems.push(format!(
                    "Entries were removed from the log: it had {size}, and now it has {}.",
                    db.len()
                ));
            } else if hex(&db.tree().root_at(size)) != root {
                problems.push(format!(
                    "The log was changed: its first {size} entries are not the ones it had."
                ));
            }
        }
        problems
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
            } else if let Some(e) = log.sealed.iter().find(|e| e.id == id) {
                keep_only(&self.root.join(&id), &e.files)?;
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

fn check_writer(page: &Page, writer: &str) -> Result<(), UserError> {
    if page.writer != writer {
        user("This statement was opened somewhere else. Reload the page to go on with it here.")?;
    }
    Ok(())
}

fn read_spoken(folder: &Path, n: usize) -> Result<Option<Spoken>> {
    match fs::read(folder.join(recording_names(n)?.1)) {
        Ok(data) => Ok(Some(serde_json::from_slice(&data)?)),
        Err(_) => Ok(None),
    }
}

/// Remove what is left of the draft from the folder of a sealed statement.
fn keep_only(folder: &Path, files: &BTreeMap<String, String>) -> std::io::Result<()> {
    if !folder.join(PAGE).exists() {
        return Ok(()); // done, or from before there were drafts
    }
    for item in fs::read_dir(folder)? {
        let name = item?.file_name().to_string_lossy().into_owned();
        if name != PAGE && !files.contains_key(&name) {
            fs::remove_file(folder.join(name))?;
        }
    }
    fs::remove_file(folder.join(PAGE)) // last, so that this can be cut off
}

fn media_type(name: &str) -> &'static str {
    if name.ends_with(".png") {
        "image/png"
    } else {
        "image/jpeg"
    }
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

pub fn file_hash(path: &Path) -> std::io::Result<String> {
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
pub mod tests;
