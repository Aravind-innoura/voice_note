//! A child process that runs native code, so that a crash or a hang there can't harm
//! the server. It answers requests one at a time, as lines of JSON.

use anyhow::{Context, Result};
use serde::{Serialize, de::DeserializeOwned};
use std::ffi::OsStr;
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

/// Marks the answers, so that anything native code prints is ignored.
const MARK: &str = "VOICE-NOTE ";

/// How a child process let us down.
pub enum Lost {
    Crashed(String),
    TooSlow(Duration),
}

pub struct Process<A> {
    child: Child,
    lines: Receiver<A>,
    pub used: Instant,
}

impl<A: DeserializeOwned + Send + 'static> Process<A> {
    /// Start this program again as a child, with these arguments.
    pub fn start(arguments: &[&OsStr]) -> Result<Self> {
        // Still right after an update replaced the program's file
        #[cfg(target_os = "linux")]
        let program = "/proc/self/exe";
        #[cfg(not(target_os = "linux"))]
        let program = std::env::current_exe()?;
        let mut child = Command::new(program)
            .args(arguments)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .context("can't start another process")?;
        let stdout = child.stdout.take().context("no output from the process")?;
        let (send, lines) = mpsc::channel();
        std::thread::spawn(move || {
            let mut out = BufReader::new(stdout);
            let mut line = Vec::new();
            while out.read_until(b'\n', &mut line).is_ok_and(|n| n > 0) {
                if let Some(json) = line.strip_prefix(MARK.as_bytes()) {
                    let Ok(answer) = serde_json::from_slice(json) else {
                        return;
                    };
                    if send.send(answer).is_err() {
                        return;
                    }
                }
                line.clear();
            }
        });
        Ok(Self {
            child,
            lines,
            used: Instant::now(),
        })
    }

    pub fn ask(&mut self, request: &impl Serialize, limit: Duration) -> Result<A, Lost> {
        let line = serde_json::to_string(request).expect("plain data");
        let sent = self
            .child
            .stdin
            .as_mut()
            .is_some_and(|i| writeln!(i, "{line}").is_ok());
        if !sent {
            return Err(Lost::Crashed(self.how_it_ended()));
        }
        let answer = self.wait(limit)?;
        self.used = Instant::now();
        Ok(answer)
    }

    pub fn wait(&mut self, limit: Duration) -> Result<A, Lost> {
        self.lines.recv_timeout(limit).map_err(|e| match e {
            RecvTimeoutError::Timeout => Lost::TooSlow(limit),
            RecvTimeoutError::Disconnected => Lost::Crashed(self.how_it_ended()),
        })
    }
}

impl<A> Process<A> {
    fn how_it_ended(&mut self) -> String {
        for _ in 0..20 {
            if let Ok(Some(status)) = self.child.try_wait() {
                return status.to_string();
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        "it closed its output".into()
    }
}

impl<A> Drop for Process<A> {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The child's side: send one answer.
pub fn answer(answer: &impl Serialize) {
    let line = serde_json::to_string(answer).expect("plain data");
    // Start on a new line in case native code left one unfinished
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "\n{MARK}{line}");
    let _ = out.flush();
}

/// The child's side: the requests. The process ends when the server goes away, even
/// while it is busy.
pub fn requests() -> Receiver<String> {
    be_nice();
    let (send, requests) = mpsc::channel();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines().map_while(Result::ok) {
            if send.send(line).is_err() {
                return;
            }
        }
        std::process::exit(0);
    });
    requests
}

/// Camera analytics come first: run at low priority, and if the machine runs out of
/// memory let the system end this process rather than any other.
fn be_nice() {
    #[cfg(unix)]
    // SAFETY: no memory is involved.
    unsafe {
        libc::nice(15);
    }
    #[cfg(target_os = "linux")]
    let _ = std::fs::write("/proc/self/oom_score_adj", "1000");
}
