//! The server's side of search: keeps the index in step with the sealed statements, in
//! the background, and asks it questions.

use crate::audio::{UserError, user};
use crate::models;
use crate::process::{Lost, Process};
use crate::store::{Entry, Store};
use crate::text::passages;
use anyhow::{Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

/// Lists of the statements whose words and photos are in the index.
pub const TEXTS_DONE: &str = "texts.done";
pub const PHOTOS_DONE: &str = "photos.done";

#[derive(Debug, Serialize, Deserialize)]
pub enum Request {
    Text {
        id: String,
        day: i64,
        english: bool,
        /// First byte, end, and the words themselves.
        passages: Vec<(usize, usize, String)>,
    },
    Photos {
        id: String,
        day: i64,
        files: Vec<(usize, PathBuf)>,
    },
    Remove {
        ids: Vec<String>,
    },
    Find {
        text: String,
        /// A JPEG or PNG file in base64.
        photo: Option<String>,
        since: Option<i64>,
    },
}

#[derive(Debug, Serialize, Deserialize)]
pub enum Answer {
    Ready,
    Done,
    Found(Found),
    /// A problem with the question, to show to the person.
    Refused(String),
    Failed(String),
}

/// Best first.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Found {
    pub texts: Vec<TextHit>,
    pub photos: Vec<PhotoHit>,
}

/// A passage of a statement, as a span of its bytes.
#[derive(Debug, Serialize, Deserialize)]
pub struct TextHit {
    pub id: String,
    pub start: usize,
    pub end: usize,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct PhotoHit {
    pub id: String,
    pub n: usize,
}

pub struct Search {
    models: PathBuf,
    folder: PathBuf,
    idle: Option<Duration>,
    slot: Mutex<Option<Process<Answer>>>,
    failures: AtomicU64,
    /// Statements that broke the search process. They are tried again after a restart.
    skip: Mutex<HashSet<String>>,
    news: (Mutex<bool>, Condvar),
}

/// What the index lacks or should no longer have.
struct Plan {
    remove: Vec<String>,
    texts: Vec<Entry>,
    photos: Vec<Entry>,
}

fn locked<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn day(id: &str) -> i64 {
    id.get(..8).and_then(|d| d.parse().ok()).unwrap_or(0)
}

impl Search {
    pub fn new(models: PathBuf, data: &std::path::Path, idle: Option<Duration>) -> Self {
        Self {
            models,
            folder: data.join("search-1"),
            idle,
            slot: Mutex::default(),
            failures: AtomicU64::new(0),
            skip: Mutex::default(),
            news: Default::default(),
        }
    }

    pub fn installed(&self) -> bool {
        models::search_installed(&self.models)
    }

    /// Times that the search process crashed or hung since the start.
    pub fn failures(&self) -> u64 {
        self.failures.load(Ordering::Relaxed)
    }

    fn plan(&self, store: &Store) -> Plan {
        let list = |name: &str| -> HashSet<String> {
            std::fs::read_to_string(self.folder.join(name))
                .unwrap_or_default()
                .lines()
                .map(String::from)
                .collect()
        };
        let (texts, photos) = (list(TEXTS_DONE), list(PHOTOS_DONE));
        let sealed = store.sealed();
        let ids: HashSet<&str> = sealed.iter().map(|e| e.id.as_str()).collect();
        let remove: HashSet<&String> = texts
            .union(&photos)
            .filter(|id| !ids.contains(id.as_str()))
            .collect();
        let skip = locked(&self.skip);
        let missing = |done: &HashSet<String>, what: &str| -> Vec<Entry> {
            sealed
                .iter()
                .filter(|e| !done.contains(&e.id) && !skip.contains(&format!("{what} {}", e.id)))
                .cloned()
                .collect()
        };
        Plan {
            remove: remove.into_iter().cloned().collect(),
            texts: missing(&texts, "text"),
            photos: missing(&photos, "photos")
                .into_iter()
                .filter(|e| !e.photos().is_empty())
                .collect(),
        }
    }

    /// Statements that can't be found yet, because they wait for their turn.
    pub fn waiting(&self, store: &Store) -> usize {
        let plan = self.plan(store);
        if !plan.remove.is_empty() {
            return store.sealed().len(); // deleting makes the list of words again
        }
        let ids = plan.texts.iter().chain(&plan.photos).map(|e| &e.id);
        ids.collect::<HashSet<_>>().len()
    }

    /// Something was sealed or deleted.
    pub fn wake(&self) {
        *locked(&self.news.0) = true;
        self.news.1.notify_all();
    }

    /// Runs for ever, on its own thread.
    pub fn keep_up(&self, store: &Store) {
        loop {
            // Deleted words must leave the index, so this is not only for new ones. It
            // also looks by itself: the command line can delete statements too.
            if self.installed()
                && let Err(e) = self.catch_up(store)
            {
                eprintln!("Search can't be updated: {e:#}");
            }
            let news = locked(&self.news.0);
            let (mut news, _) = self
                .news
                .1
                .wait_timeout_while(news, Duration::from_secs(60), |news| !*news)
                .unwrap_or_else(PoisonError::into_inner);
            *news = false;
            drop(news);
            self.stop_if_idle();
        }
    }

    /// One statement at a time, so that a question never waits long.
    fn catch_up(&self, store: &Store) -> Result<()> {
        loop {
            let plan = self.plan(store);
            if !plan.remove.is_empty() {
                let request = Request::Remove { ids: plan.remove };
                self.change(&request, Duration::from_secs(300))?;
            } else if let Some(e) = plan.texts.first() {
                self.add(&e.id, "text", || {
                    let s = store.load(&e.id)?;
                    Ok(Request::Text {
                        id: e.id.clone(),
                        day: day(&e.id),
                        english: s.record.language == "en",
                        passages: s
                            .texts()
                            .into_iter()
                            .flat_map(|(start, text)| {
                                let found = passages(text).into_iter();
                                found.map(move |(a, b)| {
                                    (start + a, start + b, text[a..b].to_string())
                                })
                            })
                            .collect(),
                    })
                });
            } else if let Some(e) = plan.photos.first() {
                self.add(&e.id, "photos", || {
                    let files = e
                        .photos()
                        .into_iter()
                        .filter_map(|n| Some((n, store.photo(e, n)?.0)))
                        .collect();
                    Ok(Request::Photos {
                        id: e.id.clone(),
                        day: day(&e.id),
                        files,
                    })
                });
            } else {
                return Ok(());
            }
        }
    }

    fn add(&self, id: &str, what: &str, request: impl Fn() -> Result<Request>) {
        let limit = Duration::from_secs(300);
        if let Err(e) = request().and_then(|r| self.change(&r, limit)) {
            eprintln!("Search does not know the {what} of {id}: {e:#}");
            locked(&self.skip).insert(format!("{what} {id}"));
        }
    }

    fn change(&self, request: &Request, limit: Duration) -> Result<()> {
        match self.ask(request, limit)? {
            Answer::Done => Ok(()),
            _ => bail!("the search process is confused"),
        }
    }

    /// `text` or `photo`, or both, from the day `since` on, such as 20261229.
    pub fn find(&self, text: &str, photo: Option<String>, since: Option<i64>) -> Result<Found> {
        if !self.installed() {
            user("Search is not installed on this box.")?;
        }
        if text.chars().any(|c| c.is_alphabetic() && c > '\u{24f}') {
            user("Search in English.")?;
        }
        if text.len() > 2000 {
            user("Use fewer words.")?;
        }
        let request = Request::Find {
            text: text.into(),
            photo,
            since,
        };
        match self.ask(&request, Duration::from_secs(60))? {
            Answer::Found(found) => Ok(found),
            _ => bail!("the search process is confused"),
        }
    }

    /// A crash gets a second try with a new process. Being too slow does not.
    fn ask(&self, request: &Request, limit: Duration) -> Result<Answer> {
        let mut slot = locked(&self.slot);
        let mut last = String::new();
        for _ in 0..2 {
            let mut process = match slot.take() {
                Some(p) => p,
                None => self.start()?,
            };
            match process.ask(request, limit) {
                Ok(answer) => {
                    *slot = Some(process);
                    return match answer {
                        Answer::Refused(message) => Err(UserError(message).into()),
                        Answer::Failed(message) => Err(anyhow!(message)),
                        answer => Ok(answer),
                    };
                }
                Err(lost) => {
                    self.failures.fetch_add(1, Ordering::Relaxed);
                    match lost {
                        Lost::TooSlow(t) => bail!("search did not finish in {} s", t.as_secs()),
                        Lost::Crashed(how) => last = how,
                    }
                }
            }
        }
        bail!("the search process stopped twice ({last})")
    }

    fn start(&self) -> Result<Process<Answer>> {
        for again in [true, false] {
            let mut process = Process::start(&[
                "index".as_ref(),
                "--models".as_ref(),
                self.models.as_ref(),
                "--folder".as_ref(),
                self.folder.as_ref(),
            ])?;
            match process.wait(Duration::from_secs(120)) {
                Ok(Answer::Ready) => {
                    self.wake(); // it may have found damage, and have to start over
                    return Ok(process);
                }
                Ok(Answer::Failed(message)) => bail!(message),
                Ok(_) => bail!("the search process is confused"),
                Err(lost) => {
                    self.failures.fetch_add(1, Ordering::Relaxed);
                    drop(process);
                    if let (Lost::Crashed(how), true) = (lost, again) {
                        // Everything in it comes from the statements
                        eprintln!(
                            "Search stopped while it opened its index ({how}), making a new one"
                        );
                        let _ = std::fs::remove_dir_all(&self.folder);
                    }
                }
            }
        }
        bail!("search does not start")
    }

    fn stop_if_idle(&self) {
        // A busy process holds the lock, and is not idle
        if let Some(idle) = self.idle
            && let Ok(mut slot) = self.slot.try_lock()
            && slot.as_ref().is_some_and(|p| p.used.elapsed() > idle)
        {
            *slot = None;
        }
    }
}
