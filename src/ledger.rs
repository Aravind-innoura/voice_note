//! The evidence chain that this program used before Vesdb: `ledger.jsonl`, one line of
//! hashes for each statement. It is only read, to move old statements to Vesdb.

use crate::models::hex;
use crate::store::is_id;
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

#[derive(Debug, Deserialize)]
pub struct Line {
    pub seq: u64,
    pub event: String,
    pub id: String,
    pub time: String,
    #[serde(default)]
    pub files: BTreeMap<String, String>,
    pub hash: String,
}

fn sha(data: &[u8]) -> String {
    hex(&Sha256::digest(data))
}

/// All lines, or what is wrong. A last line without an end was never reported as
/// sealed: it comes from a power cut.
pub fn read(ledger: &str) -> Result<Vec<Line>, String> {
    let whole = ledger.rfind('\n').map_or(0, |i| i + 1);
    let mut prev = "0".repeat(64);
    let mut lines = Vec::new();
    for (n, text) in ledger[..whole].lines().enumerate() {
        let Some(line) = check(text, n as u64, &prev) else {
            return Err(format!(
                "Entry {n} of the old ledger was changed, or one before it was removed."
            ));
        };
        prev.clone_from(&line.hash);
        lines.push(line);
    }
    Ok(lines)
}

/// Parse a line if it is exactly what the program wrote after `prev`. Don't apply
/// `cargo clippy --fix` here: the texts must be compared, not the values.
fn check(text: &str, seq: u64, prev: &str) -> Option<Line> {
    let mut value: Value = serde_json::from_str(text).ok()?;
    let written: String = value.to_string();
    if written.as_str() != text {
        return None; // for example a repeated key
    }
    let line: Line = serde_json::from_value(value.clone()).ok()?;
    let body = value.as_object_mut()?;
    body.remove("hash");
    let ok = line.seq == seq
        && body.get("prev")?.as_str()? == prev
        && matches!(line.event.as_str(), "sealed" | "purged")
        && is_id(&line.id)
        && line.files.keys().all(|k| !k.contains(['/', '\\']))
        && sha(value.to_string().as_bytes()) == line.hash;
    ok.then_some(line)
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use serde_json::{Map, json};

    /// An event, the statement, and its files.
    type Sample<'a> = (&'a str, &'a str, &'a [(&'a str, &'a [u8])]);

    /// Lines as the old program wrote them.
    pub fn write(entries: &[Sample]) -> String {
        let mut prev = "0".repeat(64);
        let mut out = String::new();
        for (seq, (event, id, files)) in entries.iter().enumerate() {
            let files: Map<String, Value> = files
                .iter()
                .map(|(name, data)| (name.to_string(), json!(sha(data))))
                .collect();
            let mut body = json!({ "event": event, "id": id, "seq": seq, "prev": prev,
                "time": "2026-12-28T10:00:00+00:00" });
            if *event == "sealed" {
                body["files"] = json!(files);
            } else {
                body["retention_days"] = json!(60);
            }
            prev = sha(body.to_string().as_bytes());
            body["hash"] = json!(prev);
            out += &(body.to_string() + "\n");
        }
        out
    }

    #[test]
    fn every_changed_byte_is_found() {
        let id = "20261228-0123abcd";
        let good = write(&[
            ("sealed", id, &[("audio.wav", b"voice")]),
            ("sealed", "20261228-0123abce", &[("audio.wav", b"other")]),
            ("purged", id, &[]),
        ]);
        assert_eq!(read(&good).unwrap().len(), 3);
        for i in 0..good.len() - 1 {
            let mut bad = good.clone().into_bytes();
            bad[i] = if bad[i] == b'a' { b'b' } else { b'a' };
            assert!(read(&String::from_utf8(bad).unwrap()).is_err(), "byte {i}");
        }
        let l: Vec<&str> = good.lines().collect();
        assert!(read(&format!("{}\n{}\n", l[1], l[2])).is_err());
        assert!(read(&format!("{}\n{}\n", l[0], l[2])).is_err());
        assert_eq!(read(&format!("{good}{}", &l[0][..20])).unwrap().len(), 3);
    }
}
