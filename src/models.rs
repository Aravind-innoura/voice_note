//! The speech models this app offers, and their verified download.

use anyhow::{bail, Context, Result};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// One file on Hugging Face, pinned to a revision and a hash.
pub struct ModelFile {
    pub name: &'static str,
    repository: &'static str,
    revision: &'static str,
    sha256: &'static str,
    size: u64,
}

pub struct Model {
    pub id: &'static str,
    pub label: &'static str,
    /// Languages offered in the picker, best supported first.
    pub languages: &'static [(&'static str, &'static str)],
    pub file: ModelFile,
}

pub const MODELS: [Model; 3] = [
    Model {
        id: "nano",
        label: "fast",
        languages: &[("en", "English"), ("ar", "Arabic")],
        file: ModelFile {
            name: "cohere-transcribe-2.0-nano-Q8_0.gguf",
            repository: "handy-computer/cohere-transcribe-2.0-nano-gguf",
            revision: "e964315c3683c5c767418452ccce0819f455ac11",
            sha256: "2afb16bce03e75f2c25aefc3dbc0eaba8734a98a6ddb3bba50147d6b6fcbcd89",
            size: 527_797_280,
        },
    },
    Model {
        id: "accurate",
        label: "more accurate, slower",
        languages: &[("en", "English"), ("ar", "Arabic")],
        file: ModelFile {
            name: "cohere-transcribe-2.0-Q8_0.gguf",
            repository: "handy-computer/cohere-transcribe-2.0-gguf",
            revision: "c5ee570b152bafdede71a08da15a10526d889209",
            sha256: "5541edf296d1c2eac72aa299d653ad750dc1161c8986e1a3df560c3f1507d9ca",
            size: 2_352_361_856,
        },
    },
    Model {
        id: "hindi",
        label: "slower",
        languages: &[("hi", "Hindi"), ("en", "English")],
        file: ModelFile {
            name: "Qwen3-ASR-1.7B-Q8_0.gguf",
            repository: "handy-computer/Qwen3-ASR-1.7B-gguf",
            revision: "92282af1610a2db19d66f2bef1e260f5deca782d",
            sha256: "9a0d81792dfea2d5f278b8a63deb3ea6e02139ce42c2301f32ea19c4f77526b7",
            size: 2_185_030_624,
        },
    },
];

/// Fixed text and no speech recognition, to try the app without a model.
pub const DEMO: Model = Model {
    id: "demo",
    label: "demo",
    languages: &[("en", "English")],
    file: ModelFile {
        name: "demo",
        repository: "",
        revision: "",
        sha256: "",
        size: 0,
    },
};

/// Finds the parts of a recording that hold speech. Every model needs it.
pub const SPEECH_DETECTOR: ModelFile = ModelFile {
    name: "silero-vad-v6.2-F32.gguf",
    repository: "handy-computer/silero-vad-v6.2-gguf",
    revision: "97bbd75179f535e4708bccdf61e9278b8b60dfc7",
    sha256: "0d871a800c420fdd5d1b17a3aea4296d1c39608f0ff4a9295eb76457eb1c88e6",
    size: 1_241_056,
};

pub fn find(id: &str) -> Option<&'static Model> {
    static ALL: [Model; 3] = MODELS;
    static ONLY_DEMO: Model = DEMO;
    if id == DEMO.id {
        return Some(&ONLY_DEMO);
    }
    ALL.iter().find(|m| m.id == id)
}

impl Model {
    pub fn installed(&self, folder: &Path) -> bool {
        self.id == DEMO.id || (self.file.ready(folder) && SPEECH_DETECTOR.ready(folder))
    }

    pub fn speaks(&self, language: &str) -> bool {
        self.languages.iter().any(|(code, _)| *code == language)
    }
}

impl ModelFile {
    pub fn path(&self, folder: &Path) -> PathBuf {
        folder.join(self.name)
    }

    /// Downloads are only renamed into place after the hash matched, so the size is
    /// enough to see that the file is whole.
    fn ready(&self, folder: &Path) -> bool {
        fs::metadata(self.path(folder)).is_ok_and(|m| m.len() == self.size)
    }

    /// Download into `folder`, unless it is already there. An interrupted download
    /// continues where it stopped.
    pub fn download(&self, folder: &Path) -> Result<()> {
        if self.ready(folder) {
            println!("{} is already there", self.name);
            return Ok(());
        }
        fs::create_dir_all(folder).with_context(|| format!("can't create {}", folder.display()))?;
        let part = folder.join(format!("{}.part", self.name));
        let mut hash = Sha256::new();
        let mut have = 0;
        if let Ok(mut old) = File::open(&part) {
            have = std::io::copy(&mut old, &mut hash)?;
            if have >= self.size {
                fs::remove_file(&part)?;
                hash = Sha256::new();
                have = 0;
            }
        }
        let url = format!(
            "https://huggingface.co/{}/resolve/{}/{}",
            self.repository, self.revision, self.name
        );
        println!("Downloading {} ({} MB)", self.name, self.size / 1_000_000);
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_connect(Some(Duration::from_secs(30)))
            .timeout_recv_response(Some(Duration::from_secs(60)))
            .build()
            .into();
        let mut request = agent.get(&url);
        if have > 0 {
            request = request.header("Range", format!("bytes={have}-"));
        }
        let response = request.call().context("the download did not start")?;
        if have > 0 && response.status() != 206 {
            // The server sends the whole file again
            hash = Sha256::new();
            have = 0;
        }
        let mut file = File::options()
            .create(true)
            .write(true)
            .append(have > 0)
            .truncate(have == 0)
            .open(&part)?;
        let mut body = response
            .into_body()
            .into_reader()
            .take(self.size - have + 1);
        let mut block = vec![0; 1 << 20];
        let mut shown = have * 10 / self.size;
        loop {
            let n = body
                .read(&mut block)
                .context("the download stopped, run it again to continue")?;
            if n == 0 {
                break;
            }
            file.write_all(&block[..n])?;
            hash.update(&block[..n]);
            have += n as u64;
            if have * 10 / self.size > shown {
                shown = have * 10 / self.size;
                println!("  {}%", (shown * 10).min(100));
            }
        }
        file.sync_all()?;
        if have < self.size {
            bail!("the download stopped, run it again to continue");
        }
        if hex(&hash.finalize()) != self.sha256 {
            fs::remove_file(&part)?;
            bail!("{} is not the expected file, so it was deleted", self.name);
        }
        fs::rename(&part, self.path(folder))?;
        Ok(())
    }
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
