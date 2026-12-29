//! Runs the real program with the demo engine, over HTTP.

use serde_json::{Value, json};
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

struct Server {
    child: Child,
    url: String,
    data: tempfile::TempDir,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn program() -> Command {
    Command::new(env!("CARGO_BIN_EXE_voice-note"))
}

fn start(options: &[&str], fault: &str) -> Server {
    let data = tempfile::tempdir().unwrap();
    let mut child = program()
        .args([
            "serve",
            "--model",
            "demo",
            "--listen",
            "127.0.0.1:0",
            "--data",
        ])
        .arg(data.path())
        .args(options)
        .env("VOICE_NOTE_DEMO_FAULT", fault)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let url = line
        .split_whitespace()
        .nth(1)
        .expect("an address")
        .to_string();
    Server { child, url, data }
}

fn wav(seconds: u32) -> Vec<u8> {
    let n = 16_000 * seconds;
    let mut out =
        b"RIFF....WAVEfmt \x10\0\0\0\x01\0\x01\0\x80\x3e\0\0\0\x7d\0\0\x02\0\x10\0data".to_vec();
    out.extend((n * 2).to_le_bytes());
    out.extend((0..n).flat_map(|i| (((f64::from(i) * 0.1).sin() * 6000.0) as i16).to_le_bytes()));
    out
}

impl Server {
    fn call(&self, path: &str, body: Option<&[u8]>, headers: &[(&str, &str)]) -> (u16, Vec<u8>) {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .build()
            .into();
        let url = format!("{}{path}", self.url);
        let mut response = match body {
            None => agent.get(&url).call().unwrap(),
            Some(b) => {
                let mut r = agent.post(&url);
                for (k, v) in headers {
                    r = r.header(*k, *v);
                }
                r.send(b).unwrap()
            }
        };
        let status = response.status().as_u16();
        (status, response.body_mut().read_to_vec().unwrap())
    }

    fn get(&self, path: &str) -> (u16, Vec<u8>) {
        self.call(path, None, &[])
    }

    fn post(&self, path: &str, body: &[u8]) -> (u16, Value) {
        let (status, body) = self.call(path, Some(body), &[("X-Statement", "1")]);
        (status, serde_json::from_slice(&body).unwrap())
    }

    fn failures(&self) -> u64 {
        let (status, body) = self.get("/healthz");
        assert_eq!(status, 200);
        serde_json::from_slice::<Value>(&body).unwrap()["speech_engine_failures"]
            .as_u64()
            .unwrap()
    }

    /// Statement folders on disk.
    fn folders(&self) -> usize {
        std::fs::read_dir(self.data.path())
            .unwrap()
            .filter(|e| {
                let name = e.as_ref().unwrap().file_name();
                name.to_string_lossy().starts_with("20")
            })
            .count()
    }
}

fn seal(text: &str) -> Vec<u8> {
    json!({ "text": text, "speaker": "<b>A</b>", "reviewer": "R", "checked": true, "consent": true })
        .to_string()
        .into_bytes()
}

#[test]
fn records_corrects_and_seals() {
    let s = start(&[], "noise");
    let (status, new) = s.post("/api/statements", &wav(3));
    assert_eq!(status, 200, "{new}");
    let id = new["id"].as_str().unwrap();
    assert!(new["text"].as_str().unwrap().starts_with("At about 14:20"));

    for missing in ["text", "speaker", "reviewer", "checked", "consent"] {
        let mut body: Value = serde_json::from_slice(&seal("x")).unwrap();
        body.as_object_mut().unwrap().remove(missing);
        assert_eq!(
            s.post(
                &format!("/api/statements/{id}/seal"),
                body.to_string().as_bytes()
            )
            .0,
            400
        );
    }
    let photo = b"\xff\xd8\xff a photo";
    let photos = format!("/api/statements/{id}/photos");
    assert_eq!(s.post(&format!("{photos}/1"), b"<svg>").0, 400);
    assert_eq!(s.post(&format!("{photos}/1"), photo).0, 200);
    let mut large = photo.to_vec();
    large.resize(24_000_000, 0); // larger than any recording
    assert_eq!(s.post(&format!("{photos}/2"), &large).0, 200);
    let mut body: Value = serde_json::from_slice(&seal("It was not safe.")).unwrap();
    body["photos"] = json!(1);
    let (status, done) = s.post(
        &format!("/api/statements/{id}/seal"),
        body.to_string().as_bytes(),
    );
    assert_eq!(status, 200, "{done}");
    assert_eq!(
        s.post(&format!("/api/statements/{id}/seal"), &seal("Changed."))
            .0,
        400
    );

    let (_, report) = s.get(&format!("/report/{id}"));
    let report = String::from_utf8(report).unwrap();
    assert!(report.contains("Evidence check passed") && report.contains("&lt;b&gt;A"));
    assert!(!report.contains("<b>A</b>") && report.contains(done["hash"].as_str().unwrap()));
    assert_eq!(s.get(&format!("/audio/{id}")).1, wav(3));
    assert!(report.contains(&format!("/photo/{id}/1")));
    assert!(
        !report.contains(&format!("/photo/{id}/2")),
        "taken off again"
    );
    assert_eq!(s.get(&format!("/photo/{id}/1")), (200, photo.to_vec()));
    assert_eq!(s.get(&format!("/photo/{id}/2")).0, 404);
    assert_eq!(s.post(&format!("{photos}/1"), photo).0, 400, "sealed");

    // Someone edits the text on disk
    let log = s.data.path().join("vesdb/payloads.log");
    let mut data = std::fs::read(&log).unwrap();
    let at = data.windows(8).position(|w| w == b"not safe").unwrap();
    data[at..at + 3].copy_from_slice(b"now");
    std::fs::write(&log, data).unwrap();
    let (_, report) = s.get(&format!("/report/{id}"));
    assert!(
        String::from_utf8(report)
            .unwrap()
            .contains("Evidence check failed")
    );
    let problems = |v: &Value| v["problems"].as_array().unwrap().len();
    assert!(problems(&s.post("/api/verify", b"").1) > 0);
    let list: Value = serde_json::from_slice(&s.get("/api/statements").1).unwrap();
    assert!(problems(&list) > 0);
    let verify = program()
        .args(["verify", "--data"])
        .arg(s.data.path())
        .output()
        .unwrap();
    assert!(!verify.status.success());
}

#[test]
fn photo_notes_are_sealed_and_shown() {
    let s = start(&[], "");
    let new = || {
        let (status, r) = s.post("/api/statements", &wav(2));
        assert_eq!(status, 200, "{r}");
        r["id"].as_str().unwrap().to_string()
    };
    let (id, spoken) = (new(), new());
    let photo = format!("/api/statements/{id}/photos/1");
    assert_eq!(s.post(&photo, b"\xff\xd8\xff a photo").0, 200);
    let send = |note: Value| {
        let mut body: Value = serde_json::from_slice(&seal("It fell.")).unwrap();
        body["photos"] = json!(1);
        body["notes"] = json!([note]);
        s.post(
            &format!("/api/statements/{id}/seal"),
            body.to_string().as_bytes(),
        )
    };
    let good = json!({ "draft": spoken, "photo": 1, "text": "The <rail> is bent.",
        "x": 0.25, "y": 0.5, "width": 0.125, "height": 0.25 });
    for (key, bad) in [
        ("x", json!(0.9)),
        ("width", json!("\"><script>")),
        ("photo", json!(2)),
        ("text", json!(" ")),
        ("draft", json!("20260101-00000000")),
    ] {
        let mut note = good.clone();
        note[key] = bad;
        assert_eq!(send(note).0, 400, "{key}");
    }
    let (status, r) = send(good);
    assert_eq!(status, 200, "{r}");
    let (_, report) = s.get(&format!("/report/{id}"));
    let report = String::from_utf8(report).unwrap();
    assert!(report.contains("Evidence check passed"));
    assert!(report.contains("The &lt;rail&gt; is bent."));
    assert!(report.contains(r#"<rect x="25.00%" y="50.00%" width="12.50%" height="25.00%">"#));
    assert_eq!(s.get(&format!("/note/{id}/1")), (200, wav(2)));
    assert_eq!(s.get(&format!("/note/{id}/2")).0, 404);
    assert_eq!(s.folders(), 1, "the recording of the note was left behind");
}

#[test]
fn flags_are_counted_in_characters() {
    let s = start(&[], "");
    let (_, r) = s.post(
        "/api/check",
        json!({ "text": "👷 été not at 9" }).to_string().as_bytes(),
    );
    assert_eq!(
        r["flags"],
        json!([[6, 9, "negation", null], [13, 14, "number", null]])
    );
}

#[test]
fn a_crash_is_retried_once() {
    let s = start(&[], "crash-once");
    let (status, r) = s.post("/api/statements", &wav(2));
    assert_eq!(status, 200, "{r}");
    assert_eq!(s.failures(), 1);
}

#[test]
fn the_server_survives_an_engine_that_always_crashes() {
    let s = start(&[], "crash");
    for n in 1..=2 {
        assert_eq!(s.post("/api/statements", &wav(2)).0, 500);
        assert_eq!(s.failures(), n * 2);
    }
    assert_eq!(s.folders(), 0, "a failed recording was left behind");
}

#[test]
fn the_server_survives_an_engine_that_hangs() {
    let s = start(&["--base-timeout", "1", "--timeout-factor", "0.5"], "hang");
    let begin = Instant::now();
    std::thread::scope(|scope| {
        let hung = scope.spawn(|| s.post("/api/statements", &wav(2)).0);
        std::thread::sleep(Duration::from_millis(500));
        let asked = Instant::now();
        assert_eq!(s.get("/api/statements").0, 200);
        assert!(
            asked.elapsed() < Duration::from_millis(400),
            "the rest of the server waited"
        );
        assert_eq!(hung.join().unwrap(), 500);
    });
    assert!(begin.elapsed() < Duration::from_secs(5));
    assert_eq!(s.failures(), 1);
}

#[test]
fn refuses_bad_requests() {
    let s = start(&[], "");
    let audio = wav(2);
    assert_eq!(
        s.call("/api/statements", Some(&audio), &[]).0,
        403,
        "forged by another site"
    );
    assert_eq!(s.post("/api/statements", b"RIFF").0, 400);
    assert_eq!(s.post("/api/statements?choice=accurate", &audio).0, 400);
    assert_eq!(
        s.post("/api/statements/20260101-00000000/seal", &seal("x"))
            .0,
        400
    );
    for path in [
        "/report/20260101-00000000",
        "/audio/..%2F..%2Fetc",
        "/nothing",
    ] {
        assert_eq!(s.get(path).0, 404, "{path}");
    }
    assert_eq!(s.folders(), 0);
}

#[test]
fn speaks_openai() {
    let s = start(&[], "");
    let ask = |v: Value| {
        let head = [("Content-Type", "application/json")];
        let (status, body) = s.call(
            "/v1/chat/completions",
            Some(v.to_string().as_bytes()),
            &head,
        );
        (status, serde_json::from_slice::<Value>(&body).unwrap())
    };
    use base64::prelude::*;
    let part = json!({ "type": "input_audio",
        "input_audio": { "data": BASE64_STANDARD.encode(wav(2)), "format": "wav" } });
    let good = json!({ "model": "demo", "messages": [{ "role": "user", "content": [part] }] });
    let (status, r) = ask(good.clone());
    assert_eq!(status, 200, "{r}");
    assert!(
        r["choices"][0]["message"]["content"]
            .as_str()
            .unwrap()
            .contains("V-203")
    );
    let mut streaming = good;
    streaming["stream"] = json!(true);
    for bad in [
        streaming,
        json!({}),
        json!({ "messages": 3 }),
        json!({ "messages": [{ "content": "hi" }] }),
    ] {
        let (status, r) = ask(bad);
        assert_eq!(status, 400);
        assert!(r["error"]["message"].is_string());
    }
    assert_eq!(s.folders(), 0);
}

#[test]
fn never_opens_to_the_network_without_tls() {
    let data = tempfile::tempdir().unwrap();
    let out = program()
        .args([
            "serve",
            "--model",
            "demo",
            "--listen",
            "0.0.0.0:0",
            "--data",
        ])
        .arg(data.path())
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("--cert"));
}
