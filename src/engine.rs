//! The server's side of the speech engine: owns the only worker process, watches the
//! clock, and replaces a worker that crashed or hung.

use crate::audio::UserError;
use crate::models::Model;
use crate::process::{Lost, Process};
use crate::worker::{Request, Response, Transcript};
use anyhow::{Result, anyhow, bail};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

pub struct Config {
    pub models: PathBuf,
    pub threads: u16,
    /// Time to load a model.
    pub load_timeout: Duration,
    /// Time allowed for any recording...
    pub base_timeout: Duration,
    /// ...plus this many times its length.
    pub timeout_factor: f64,
    /// Stop the worker after this long without work, to free its memory.
    pub idle: Option<Duration>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            models: "models".into(),
            threads: 2,
            load_timeout: Duration::from_secs(120),
            base_timeout: Duration::from_secs(60),
            timeout_factor: 10.0,
            idle: Some(Duration::from_secs(600)),
        }
    }
}

struct Worker {
    model: &'static str,
    process: Process<Response>,
}

pub struct Engine {
    config: Config,
    slot: Mutex<Option<Worker>>,
    failures: AtomicU64,
}

impl Engine {
    pub fn new(config: Config) -> Arc<Self> {
        let engine = Arc::new(Self {
            config,
            slot: Mutex::new(None),
            failures: AtomicU64::new(0),
        });
        if let Some(idle) = engine.config.idle {
            let weak = Arc::downgrade(&engine);
            std::thread::spawn(move || stop_when_idle(&weak, idle));
        }
        engine
    }

    /// Workers that crashed or hung since the start.
    pub fn failures(&self) -> u64 {
        self.failures.load(Ordering::Relaxed)
    }

    fn slot(&self) -> MutexGuard<'_, Option<Worker>> {
        self.slot.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Transcribe a file. Waits for its turn: there is one worker and it does one
    /// recording at a time. Problems with the recording are [`UserError`]s.
    pub fn transcribe(
        &self,
        model: &'static Model,
        language: &str,
        path: &Path,
        seconds: f64,
    ) -> Result<Transcript> {
        let limit = self.config.base_timeout
            + Duration::from_secs_f64(seconds * self.config.timeout_factor);
        let request = Request {
            path: std::path::absolute(path)?,
            language: language.into(),
        };
        let mut slot = self.slot();
        let mut last = String::new();
        // A crash may be bad luck, such as the system running out of memory, so it
        // gets a second try. A worker that is too slow would be too slow again.
        for _ in 0..2 {
            let worker = match slot.take() {
                Some(w) if w.model == model.id => w,
                other => {
                    drop(other); // frees the memory before loading the next model
                    self.start(model).inspect_err(|_| {
                        self.failures.fetch_add(1, Ordering::Relaxed);
                    })?
                }
            };
            let mut worker = worker;
            match worker.process.ask(&request, limit) {
                Ok(response) => {
                    *slot = Some(worker);
                    return match response {
                        Response::Done(t) => Ok(t),
                        Response::Refused(message) => Err(UserError(message).into()),
                        Response::Failed(message) => Err(anyhow!(message)),
                        Response::Ready => Err(anyhow!("the speech engine is confused")),
                    };
                }
                Err(lost) => {
                    self.failures.fetch_add(1, Ordering::Relaxed);
                    match lost {
                        Lost::TooSlow(t) => {
                            bail!("the speech engine did not finish in {} s", t.as_secs())
                        }
                        Lost::Crashed(how) => {
                            eprintln!("The speech engine stopped ({how}), starting it again");
                            last = how;
                        }
                    }
                }
            }
        }
        bail!("the speech engine stopped twice ({last})")
    }

    fn start(&self, model: &'static Model) -> Result<Worker> {
        let threads = self.config.threads.to_string();
        let mut process = Process::start(&[
            "worker".as_ref(),
            "--models".as_ref(),
            self.config.models.as_ref(),
            "--model".as_ref(),
            model.id.as_ref(),
            "--threads".as_ref(),
            threads.as_ref(),
        ])?;
        match process.wait(self.config.load_timeout) {
            Ok(Response::Ready) => Ok(Worker {
                model: model.id,
                process,
            }),
            Ok(Response::Failed(message)) => bail!(message),
            Ok(_) => bail!("the speech engine is confused"),
            Err(Lost::TooSlow(t)) => bail!("the model did not load in {} s", t.as_secs()),
            Err(Lost::Crashed(how)) => bail!("the speech engine stopped while loading ({how})"),
        }
    }
}

fn stop_when_idle(engine: &Weak<Engine>, idle: Duration) {
    loop {
        std::thread::sleep((idle / 4).clamp(Duration::from_millis(50), Duration::from_secs(30)));
        let Some(engine) = engine.upgrade() else {
            return;
        };
        // A busy engine holds the lock, and is not idle
        if let Ok(mut slot) = engine.slot.try_lock()
            && slot
                .as_ref()
                .is_some_and(|w| w.process.used.elapsed() > idle)
        {
            *slot = None;
        }
    }
}
