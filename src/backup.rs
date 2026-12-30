//! Copies of the evidence in another place, such as a folder of another machine.
//!
//! The copy is a folder like the data folder. It only takes what passes the evidence
//! check, and only if the log still continues every root that was copied before. So a
//! damaged or shortened log never replaces a good copy, and is noticed.
//!
//! The copy can be used at any moment: the files come first, then the log that names
//! them, and only then are deleted statements removed. See `proofs/backup.lean`.

use crate::audio::user;
use crate::store::{Entry, LOG_FILES, Store, file_hash, is_id, private_file, replace_safely};
use anyhow::{Context, Result, bail};
use chrono::{DateTime, Local, SecondsFormat, Utc};
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

/// Says that a folder is a backup, and of which box. Without it nothing is written: a
/// network folder that is not mounted looks like an empty folder on the same disk.
const MARKER: &str = "voice-note-backup";
/// A line for each new state of the log: number of events, root, time.
pub const ROOTS: &str = "roots.txt";
const LOG: &str = "vesdb";
const NEW: &str = "vesdb.new";
const OLD: &str = "vesdb.old";
/// Other files to copy, if they are there.
const REST: [&str; 5] = [
    "vesdb.key",
    "vesdb.key.pub",
    "people.json",
    "access",
    "ledger.jsonl",
];

/// How often the server looks whether there is something to do.
pub const LOOK: Duration = Duration::from_secs(60);
/// Seconds between backups if statements or people are new, and if not.
const NEW_AFTER: i64 = 10 * 60;
const SAME_AFTER: i64 = 3600;
const LATE_HOURS: i64 = 24;

#[derive(Default)]
struct State {
    /// Events in the log and time at the last good backup.
    done: Option<(u64, i64)>,
    problem: Option<String>,
}

/// The backups that the server makes.
pub struct Backup {
    to: PathBuf,
    started: i64,
    state: Mutex<State>,
}

impl Backup {
    pub fn new(to: PathBuf) -> Self {
        Self {
            to,
            started: Utc::now().timestamp(),
            state: Mutex::default(),
        }
    }

    /// Make a backup if it is time. After a problem, try again at once.
    pub fn keep_up(&self, store: &Store) {
        let state = || self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let size = store.head().0;
        let wait = {
            let state = state();
            state.done.filter(|_| state.problem.is_none())
        };
        if let Some((n, at)) = wait {
            let people = fs::metadata(store.root().join("people.json"));
            let people = people.and_then(|m| m.modified()).map(DateTime::<Utc>::from);
            let new = n != size || people.is_ok_and(|t| t.timestamp() >= at);
            let after = if new { NEW_AFTER } else { SAME_AFTER };
            if Utc::now().timestamp() < at + after {
                return;
            }
        }
        let result = run(store, &self.to);
        let mut state = state();
        match result {
            Ok(size) => {
                state.done = Some((size, Utc::now().timestamp()));
                state.problem = None;
            }
            Err(e) => {
                eprintln!("Backup: {e:#}");
                state.problem = Some(format!("{e:#}"));
            }
        }
    }

    /// Time of the last good backup since the start, and what is wrong, if anything. A
    /// network folder that hangs gives no error, so being late counts as one.
    pub fn status(&self) -> (Option<i64>, Option<String>) {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let at = state.done.map(|(_, at)| at);
        let late = Utc::now().timestamp() - at.unwrap_or(self.started) > LATE_HOURS * 3600;
        let problem = state.problem.clone();
        let late = late.then(|| format!("No backup for more than {LATE_HOURS} hours."));
        (at, problem.or(late))
    }
}

/// Make `to` the backup folder of this box. It must be empty.
pub fn start(store: &Store, data: &Path, to: &Path) -> Result<()> {
    fs::create_dir_all(to).with_context(|| format!("can't create {}", to.display()))?;
    if to.join(MARKER).exists() {
        return Ok(());
    }
    if fs::read_dir(to)?.next().is_some() {
        bail!("{} is not empty. Use an empty folder", to.display());
    }
    if same_disk(data, to)? {
        println!(
            "Warning: this is the same disk as the statements. If the disk fails, both are \
             lost. Use a folder of another machine."
        );
    }
    replace_safely(&to.join(MARKER), store.name()?.as_bytes())?;
    Ok(())
}

fn same_disk(a: &Path, b: &Path) -> Result<bool> {
    use std::os::unix::fs::MetadataExt;
    Ok(fs::metadata(a)?.dev() == fs::metadata(b)?.dev())
}

/// Copy what is new. Returns the number of events in the copied log.
pub fn run(store: &Store, to: &Path) -> Result<u64> {
    match fs::read_to_string(to.join(MARKER)) {
        Err(_) => bail!(
            "{} is not a backup folder. Is it connected? For a new one, run: voice-note \
             backup --to <folder>",
            to.display()
        ),
        Ok(name) if name != store.name()? => {
            bail!("{} is the backup of another box", to.display())
        }
        Ok(_) => {}
    }
    if !to.join(LOG).exists() && to.join(OLD).exists() {
        fs::rename(to.join(OLD), to.join(LOG))?; // cut off between two renames
    }
    let copy = store.snapshot()?;
    let roots = match fs::read_to_string(to.join(ROOTS)) {
        Ok(t) => t,
        Err(_) if to.join(LOG).exists() => bail!(
            "{ROOTS} is missing in the backup, so nobody can tell whether the log was \
             changed. Look into it, and then start a new backup folder"
        ),
        Err(_) => String::new(),
    };
    let changed = copy.check_roots(&roots);
    if !changed.is_empty() {
        bail!(
            "{} The backup was left as it is",
            changed.first().map_or("", String::as_str)
        );
    }

    let mut problems = Vec::new();
    let entries = copy.sealed();
    for entry in &entries {
        if let Err(e) = copy_files(store, entry, to)
            && store.sealed().iter().any(|e| e.id == entry.id)
        {
            problems.push(format!("{}: {e:#}", entry.id));
        }
    }
    if let Some(first) = problems.first() {
        // The log must not name files that the backup does not have
        bail!("{} statements can't be copied. {first}", problems.len());
    }
    for name in REST {
        if let Ok(data) = fs::read(store.root().join(name)) {
            replace_safely(&to.join(name), &data)?;
        }
    }

    for left in [NEW, OLD] {
        if to.join(left).exists() {
            fs::remove_dir_all(to.join(left))?;
        }
    }
    fs::create_dir(to.join(NEW))?;
    for name in LOG_FILES {
        copy_file(&copy.log_folder().join(name), &to.join(NEW).join(name))?;
    }
    if to.join(LOG).exists() {
        fs::rename(to.join(LOG), to.join(OLD))?;
    }
    fs::rename(to.join(NEW), to.join(LOG))?;
    if to.join(OLD).exists() {
        fs::remove_dir_all(to.join(OLD))?; // it can hold words that were deleted
    }

    let keep: HashSet<&str> = entries.iter().map(|e| e.id.as_str()).collect();
    for item in fs::read_dir(to)? {
        let name = item?.file_name().to_string_lossy().into_owned();
        if is_id(&name) && !keep.contains(name.as_str()) {
            fs::remove_dir_all(to.join(name))?;
        }
    }

    let (size, root) = copy.head();
    let line = format!("{size} {root} ");
    if size > 0 && !roots.lines().any(|l| l.starts_with(&line)) {
        let time = Local::now().to_rfc3339_opts(SecondsFormat::Secs, false);
        let mut f = File::options()
            .create(true)
            .append(true)
            .open(to.join(ROOTS))?;
        f.write_all(format!("{line}{time}\n").as_bytes())?;
        f.sync_all()?;
    }
    Ok(size)
}

/// The voice and photos of a statement. They never change once it is sealed.
fn copy_files(store: &Store, entry: &Entry, to: &Path) -> Result<()> {
    let folder = to.join(&entry.id);
    fs::create_dir_all(&folder)?;
    for (name, hash) in &entry.files {
        let from = store.root().join(&entry.id).join(name);
        let target = folder.join(name);
        let size = |p: &Path| fs::metadata(p).map(|m| m.len()).ok();
        if size(&target).is_some() && (size(&target) == size(&from) || file_hash(&target)? == *hash)
        {
            continue;
        }
        if file_hash(&from).with_context(|| format!("can't read {name}"))? != *hash {
            bail!("{name} was changed after sealing");
        }
        let part = folder.join("part");
        copy_file(&from, &part)?;
        if file_hash(&part)? != *hash {
            bail!("{name} did not arrive as it was sent");
        }
        fs::rename(&part, &target)?;
    }
    Ok(())
}

/// Without the permissions: some network folders refuse to set them.
fn copy_file(from: &Path, to: &Path) -> Result<()> {
    let copy = || -> std::io::Result<()> {
        let mut out = private_file(to)?;
        std::io::copy(&mut File::open(from)?, &mut out)?;
        out.sync_all()
    };
    copy().with_context(|| format!("can't write {}", to.display()))
}

/// Make a data folder from a backup, and check it.
pub fn restore(from: &Path, data: &Path) -> Result<(u64, String)> {
    if !from.join(MARKER).exists() {
        bail!("{} is not a backup folder", from.display());
    }
    if data.exists() && fs::read_dir(data)?.next().is_some() {
        bail!(
            "{} is not empty. Move it away first, and keep it until the restored one works",
            data.display()
        );
    }
    crate::store::make_folder(data)?;
    let log = [LOG, OLD].map(|n| from.join(n));
    let log = log.iter().find(|p| p.exists()).context("there is no log")?;
    copy_folder(log, &data.join(LOG))?;
    for name in REST {
        if from.join(name).exists() {
            copy_file(&from.join(name), &data.join(name))?;
        }
    }
    for item in fs::read_dir(from)? {
        let name = item?.file_name().to_string_lossy().into_owned();
        if is_id(&name) {
            copy_folder(&from.join(&name), &data.join(&name))?;
        }
    }
    let store = Store::open(data)?;
    let mut problems = store.verify();
    problems.extend(store.check_roots(&fs::read_to_string(from.join(ROOTS))?));
    if !problems.is_empty() {
        user(format!(
            "The backup does not pass the evidence check.\n{}",
            problems.join("\n")
        ))?;
    }
    Ok(store.head())
}

fn copy_folder(from: &Path, to: &Path) -> Result<()> {
    fs::create_dir(to)?;
    for item in fs::read_dir(from)? {
        let item = item?;
        if item.file_type()?.is_file() {
            copy_file(&item.path(), &to.join(item.file_name()))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::tests::{sealed, store};

    #[test]
    fn copies_what_is_new_and_restores() {
        let (dir, s) = store();
        let (data, to, new) = (
            s.root().to_path_buf(),
            dir.path().join("to"),
            dir.path().join("new"),
        );
        let one = sealed(&s, "one");
        fs::create_dir(&to).unwrap();
        assert!(run(&s, &to).is_err(), "a folder that is not connected");
        start(&s, &data, &to).unwrap();
        run(&s, &to).unwrap();
        let two = sealed(&s, "two");
        run(&s, &to).unwrap();
        run(&s, &to).unwrap();
        let roots = fs::read_to_string(to.join(ROOTS)).unwrap();
        assert_eq!(roots.lines().count(), 2, "one line for each state");

        assert!(restore(&to, &data).is_err(), "over the present one");
        assert_eq!(restore(&to, &new).unwrap(), s.head());
        let back = Store::open(&new).unwrap();
        assert_eq!(back.load(&one).unwrap().corrected, "one");
        assert_eq!(back.load(&two).unwrap().corrected, "two");
        // The restored box goes on with the same backup
        sealed(&back, "three");
        run(&back, &to).unwrap();
        drop(back);

        // Cut off between two renames
        fs::rename(to.join(LOG), to.join(OLD)).unwrap();
        fs::remove_dir_all(&new).unwrap();
        restore(&to, &new).unwrap();
        run(&Store::open(&new).unwrap(), &to).unwrap();
        assert!(to.join(LOG).exists() && !to.join(OLD).exists());

        let (_other_dir, other) = store();
        assert!(run(&other, &to).is_err(), "another box");
    }

    #[test]
    fn a_shortened_or_changed_box_never_replaces_the_copy() {
        let (dir, s) = store();
        let (data, to) = (s.root().to_path_buf(), dir.path().join("to"));
        let one = sealed(&s, "one");
        start(&s, &data, &to).unwrap();
        run(&s, &to).unwrap();
        let before: Vec<Vec<u8>> = LOG_FILES
            .iter()
            .map(|f| fs::read(data.join(LOG).join(f)).unwrap())
            .collect();
        sealed(&s, "two");
        run(&s, &to).unwrap();
        let roots = fs::read_to_string(to.join(ROOTS)).unwrap();
        drop(s);

        // Someone puts the older log back, so the newest statement is gone. The log
        // itself is sound: only the copy of the root tells
        for (f, d) in LOG_FILES.iter().zip(&before) {
            fs::write(data.join(LOG).join(f), d).unwrap();
        }
        let s = Store::open(&data).unwrap();
        assert_eq!(s.verify(), [""; 0]);
        assert!(s.check_roots(&roots)[0].contains("removed"));
        let log = fs::read(to.join(LOG).join("events.log")).unwrap();
        assert!(run(&s, &to).unwrap_err().to_string().contains("removed"));
        // Then something else is sealed, so the size is right again
        sealed(&s, "other");
        assert!(run(&s, &to).unwrap_err().to_string().contains("changed"));
        assert_eq!(fs::read(to.join(LOG).join("events.log")).unwrap(), log);

        // A damaged recording does not replace the good one either
        let audio = |root: &Path| root.join(&one).join("audio.wav");
        let good = fs::read(audio(&to)).unwrap();
        fs::write(audio(&data), b"x").unwrap();
        assert!(run(&s, &to).is_err());
        assert_eq!(fs::read(audio(&to)).unwrap(), good);
        assert!(s.check_roots("no root").len() == 1 && s.check_roots("\n").is_empty());
    }

    #[test]
    fn deleted_statements_leave_the_backup() {
        let (dir, s) = store();
        let to = dir.path().join("to");
        let old = crate::store::tests::sealed_long_ago(&s, "SECRETWORD");
        let keep = sealed(&s, "keep");
        start(&s, s.root(), &to).unwrap();
        run(&s, &to).unwrap();
        assert!(to.join(&old).exists());
        assert_eq!(s.purge(Some(60)).unwrap(), 1);
        run(&s, &to).unwrap();
        assert!(!to.join(&old).exists() && to.join(&keep).exists());
        for f in LOG_FILES {
            let data = fs::read(to.join(LOG).join(f)).unwrap();
            assert!(!data.windows(10).any(|w| w == b"SECRETWORD"), "{f}");
        }
        restore(&to, &dir.path().join("new")).unwrap();
    }
}
