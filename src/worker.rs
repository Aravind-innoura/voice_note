//! The worker process: the only place where the speech engine's native code runs.
//!
//! It loads one model and answers one request at a time, as lines of JSON on its
//! standard input and output. If it crashes, runs out of memory or hangs, the server
//! starts another one. It exits by itself when the server goes away.

use crate::audio::UserError;
use crate::text::Word;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

/// Marks the worker's answers, so that anything native code prints is ignored.
pub const MARK: &str = "VOICE-NOTE ";

pub const DEMO_TEXT: &str = "At about 14:20 I was on the pipe deck with two other men. \
    The crane was lifting a bundle of drill pipe near V-203. \
    The sling was not inspected before the lift. The wind was strong and it was raining. \
    The load swung and hit the handrail. Nobody was injured. \
    We stopped the job and called the supervisor.";

#[derive(Debug, Serialize, Deserialize)]
pub struct Request {
    pub path: PathBuf,
    pub language: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Transcript {
    pub text: String,
    /// Empty if the model gives no times.
    pub words: Vec<Word>,
    /// What the person who checks the text must know.
    pub notices: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub enum Response {
    Ready,
    Done(Transcript),
    /// A problem with the recording, to show to the person.
    Refused(String),
    Failed(String),
}

trait Engine {
    fn transcribe(&mut self, path: &Path, language: &str) -> Result<Transcript>;
}

fn answer(response: &Response) {
    let line = serde_json::to_string(response).expect("plain data");
    // Start on a new line in case native code left one unfinished
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "\n{MARK}{line}");
    let _ = out.flush();
}

pub fn run(models: &Path, model: &str, threads: u16) -> Result<()> {
    be_nice();
    let (send, requests) = std::sync::mpsc::channel();
    // Reading on its own thread, so the worker ends with the server even while busy
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines().map_while(Result::ok) {
            if send.send(line).is_err() {
                return;
            }
        }
        std::process::exit(0);
    });
    let mut engine = match load(models, model, threads) {
        Ok(engine) => engine,
        Err(e) => {
            answer(&Response::Failed(format!("can't load the model: {e:#}")));
            return Err(e);
        }
    };
    answer(&Response::Ready);
    for line in requests {
        let request: Request = serde_json::from_str(&line)?;
        answer(&match engine.transcribe(&request.path, &request.language) {
            Ok(t) => Response::Done(t),
            Err(e) => match e.downcast::<UserError>() {
                Ok(e) => Response::Refused(e.0),
                Err(e) => Response::Failed(format!("{e:#}")),
            },
        });
    }
    Ok(())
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

fn load(models: &Path, model: &str, threads: u16) -> Result<Box<dyn Engine>> {
    if model == crate::models::DEMO.id {
        return Ok(Box::new(Demo));
    }
    #[cfg(feature = "speech")]
    {
        Ok(Box::new(speech::Speech::load(models, model, threads)?))
    }
    #[cfg(not(feature = "speech"))]
    {
        let _ = (models, threads);
        anyhow::bail!("this build has no speech engine")
    }
}

struct Demo;

impl Engine for Demo {
    fn transcribe(&mut self, path: &Path, _: &str) -> Result<Transcript> {
        // Used by the tests to see that the server survives a bad engine
        match std::env::var("VOICE_NOTE_DEMO_FAULT").as_deref() {
            Ok("crash") => std::process::abort(),
            Ok("hang") => std::thread::sleep(std::time::Duration::from_secs(3600)),
            Ok("crash-once") if std::fs::create_dir(path.with_extension("crashed")).is_ok() => {
                std::process::abort()
            }
            Ok("noise") => print!("native code prints this without a new line"),
            _ => {}
        }
        Ok(Transcript {
            text: DEMO_TEXT.into(),
            ..Default::default()
        })
    }
}

#[cfg(feature = "speech")]
mod speech {
    use super::{Engine, Transcript};
    use crate::audio::{read_wav, user, RATE};
    use crate::models::{find, SPEECH_DETECTOR};
    use crate::text::{repeats, Word};
    use anyhow::{Context, Result};
    use std::path::Path;
    use transcribe_cpp::{
        Backend, Error, Model, ModelOptions, RunOptions, Session, SessionOptions, TimestampKind,
        VadOptions, VadSession,
    };

    /// Pauses longer than this are cut out.
    const GAP: i64 = 3 * RATE as i64;

    pub struct Speech {
        session: Session,
        detector: VadSession,
        word_times: bool,
    }

    impl Speech {
        pub fn load(folder: &Path, id: &str, threads: u16) -> Result<Self> {
            let model = find(id).with_context(|| format!("there is no model '{id}'"))?;
            let cpu = || ModelOptions {
                backend: Backend::Cpu,
                ..Default::default()
            };
            let asr = Model::load_with(model.file.path(folder), &cpu())?;
            let detector = Model::load_with(SPEECH_DETECTOR.path(folder), &cpu())?;
            let mut options = SessionOptions::default();
            options.n_threads = threads.into();
            Ok(Self {
                word_times: matches!(
                    asr.capabilities()?.max_timestamp_kind,
                    TimestampKind::Word | TimestampKind::Token
                ),
                session: asr.session_with(&options)?,
                detector: detector.vad_session()?,
            })
        }

        /// Parts that hold speech, in samples, with short pauses kept inside.
        fn speech(&mut self, pcm: &[f32]) -> Result<Vec<(i64, i64)>> {
            let mut options = VadOptions::default();
            // Lower than the default: a false alarm costs little, lost speech a lot
            options.threshold = 0.35;
            options.min_silence_ms = 500;
            options.speech_pad_ms = 400;
            let mut parts: Vec<(i64, i64)> = Vec::new();
            for s in self.detector.run(pcm, &options)?.segments {
                let end = s.end_sample.min(pcm.len() as i64);
                match parts.last_mut() {
                    Some(last) if s.start_sample - last.1 < GAP => last.1 = end,
                    _ => parts.push((s.start_sample, end)),
                }
            }
            Ok(parts)
        }
    }

    fn clock(samples: i64) -> String {
        let seconds = samples / RATE as i64;
        format!("{}:{:02}", seconds / 60, seconds % 60)
    }

    impl Engine for Speech {
        /// The models invent text where nobody speaks, so only speech reaches them.
        /// Anything left out is reported, never dropped silently.
        fn transcribe(&mut self, path: &Path, language: &str) -> Result<Transcript> {
            let pcm: Vec<f32> = read_wav(&std::fs::read(path)?)?
                .into_iter()
                .map(|v| f32::from(v) / 32768.0)
                .collect();
            let parts = self.speech(&pcm)?;
            if parts.is_empty() {
                user(
                    "No speech was found in the recording. Record again, closer to the microphone.",
                )?;
            }
            let mut out = Transcript::default();
            let mut at = 0;
            for &(start, end) in parts.iter().chain([&(pcm.len() as i64, 0)]) {
                if start - at >= GAP {
                    out.notices.push(format!(
                        "No speech was found from {} to {}. Listen to that part.",
                        clock(at),
                        clock(start)
                    ));
                }
                at = end;
            }
            let mut options = RunOptions::default();
            options.language = Some(language.to_string());
            if self.word_times {
                options.timestamps = TimestampKind::Word;
            }
            for (start, end) in parts {
                let t = match self
                    .session
                    .run(&pcm[start as usize..end as usize], &options)
                {
                    Err(Error::OutputTruncated { .. } | Error::OutputRepetition { .. }) => user(
                        "The model got stuck on this recording. Record it again in shorter parts.",
                    )?,
                    other => other?,
                };
                let text = t.text.trim();
                if !text.is_empty() {
                    if !out.text.is_empty() {
                        out.text.push(' ');
                    }
                    out.text.push_str(text);
                }
                let shift = start * 1000 / RATE as i64;
                out.words.extend(t.words.into_iter().map(|w| Word {
                    start_ms: w.t0_ms + shift,
                    end_ms: w.t1_ms + shift,
                    text: w.text,
                }));
            }
            if out.text.is_empty() {
                user("The model returned no text. Record again, closer to the microphone.")?;
            }
            if repeats(&out.text) {
                out.notices.push(
                    "The text repeats the same words many times. The model may have invented them."
                        .into(),
                );
            }
            Ok(out)
        }
    }
}
