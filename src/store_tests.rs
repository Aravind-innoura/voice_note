use super::*;
use crate::ledger::tests::write as old_ledger;

pub fn store() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("data")).unwrap();
    (dir, store)
}

const ME: (&str, &str) = ("me", "page");

fn speak(s: &Store, id: &str, n: usize, text: &str) {
    let t = Transcript {
        text: text.into(),
        words: vec![Word {
            start_ms: 1,
            end_ms: 2,
            text: "one".into(),
        }],
        ..Default::default()
    };
    let wav = format!("voice {n}");
    s.add_recording(id, "me", n, wav.as_bytes()).unwrap();
    let hash = file_hash(&s.recording(id, "me", n).unwrap()).unwrap();
    s.transcribed(id, "me", n, &t, 3.0, ("demo", &hash))
        .unwrap();
}

fn draft(s: &Store, text: &str) -> String {
    let id = s.create("me", "page").unwrap();
    speak(s, &id, 0, text);
    id
}

fn plain(text: &str) -> Work {
    Work {
        text: text.into(),
        speaker: "A".into(),
        consent: true,
        ..Default::default()
    }
}

fn seal(s: &Store, id: &str, work: &Work) -> Result<String> {
    let reviewer = Reviewer {
        name: "B",
        login: Some("me"),
    };
    s.seal(id, ME, work, &reviewer)
}

pub fn sealed(s: &Store, text: &str) -> String {
    let id = draft(s, text);
    seal(s, &id, &plain(text)).unwrap();
    id
}

fn note(recording: usize, photo: usize, x: f64) -> NewNote {
    let area = Area {
        x,
        y: 0.2,
        width: 0.3,
        height: 0.4,
    };
    NewNote {
        recording,
        photo,
        area,
        text: "The guard rail is missing.".into(),
    }
}

pub fn sealed_long_ago(s: &Store, text: &str) -> String {
    let id = age(s, &draft(s, text));
    seal(s, &id, &plain(text)).unwrap();
    id
}

/// All bytes of the log's files, to look for words.
fn on_disk(s: &Store) -> Vec<u8> {
    let files = fs::read_dir(s.root.join("vesdb")).unwrap();
    files
        .flat_map(|f| fs::read(f.unwrap().path()).unwrap())
        .collect()
}

fn contains(data: &[u8], word: &str) -> bool {
    data.windows(word.len()).any(|w| w == word.as_bytes())
}

/// Make the folder of a draft 61 days old.
fn age(s: &Store, id: &str) -> String {
    let day = Local::now().date_naive() - Days::new(61);
    let old = format!("{}{}", day.format("%Y%m%d"), &id[8..]);
    fs::rename(s.root.join(id), s.root.join(&old)).unwrap();
    old
}

#[test]
fn seals_once_and_reads_back() {
    let (dir, s) = store();
    let long = "The sling was not inspected. Δp ".repeat(3000);
    let id = draft(&s, &long);
    seal(&s, &id, &plain("It was not inspected. Δp")).unwrap();
    assert!(seal(&s, &id, &plain("x")).is_err());
    assert!(seal(&s, "20260101-00000000", &plain("x")).is_err());
    assert!(seal(&s, "../../etc", &plain("x")).is_err());
    let head = s.head();
    drop(s);
    let s = Store::open(&dir.path().join("data")).unwrap();
    assert_eq!(s.head(), head);
    assert_eq!(s.verify(), [""; 0]);
    let back = s.load(&id).unwrap();
    assert_eq!(back.raw, long);
    assert_eq!(back.corrected, "It was not inspected. Δp");
    assert_eq!(back.words.len(), 1);
    assert_eq!(back.record.speaker, "A");
    assert_eq!(back.record.sealed_by.as_deref(), Some("me"));
    assert_eq!(s.sealed()[0].by.as_deref(), Some("me"));
}

#[test]
fn photos_and_their_notes_are_sealed_with_the_statement() {
    let (_dir, s) = store();
    let (jpg, png) = (b"\xff\xd8\xff one", b"\x89PNG\r\n\x1a\n two");
    let id = draft(&s, "x");
    speak(&s, &id, 4, "guard real missing");
    let with = |photos: &[usize], notes: &[NewNote]| Work {
        photos: photos.into(),
        notes: notes.into(),
        ..plain("x")
    };
    s.add_photo(&id, "me", 1, png).unwrap();
    s.add_photo(&id, "me", 1, jpg).unwrap(); // sent again, now as another type
    assert!(
        seal(&s, &id, &with(&[1, 3], &[])).is_err(),
        "photo 3 is missing"
    );
    s.add_photo(&id, "me", 3, png).unwrap();
    s.add_photo(&id, "me", 2, jpg).unwrap(); // and then taken off
    for (n, data) in [(0, &jpg[..]), (MAX_PHOTOS + 1, jpg), (3, b"GIF89a")] {
        assert!(s.add_photo(&id, "me", n, data).is_err());
    }
    for bad in [
        vec![note(4, 2, 0.1)],
        vec![note(4, 1, 0.9)],
        vec![note(4, 1, f64::NAN)],
        vec![note(4, 1, 0.1), note(4, 3, 0.1)],
        vec![note(0, 1, 0.1)],
        vec![note(5, 1, 0.1)],
        vec![note(99, 1, 0.1)],
    ] {
        assert!(seal(&s, &id, &with(&[1, 3], &bad)).is_err());
    }
    // A recording that was replaced does not get the text of the old one
    s.add_recording(&id, "me", 4, b"new").unwrap();
    assert!(seal(&s, &id, &with(&[1, 3], &[note(4, 3, 0.1)])).is_err());
    speak(&s, &id, 4, "guard real missing");
    fs::write(s.root.join(&id).join("spoken-4.wav"), b"other").unwrap();
    assert!(seal(&s, &id, &with(&[1, 3], &[note(4, 3, 0.1)])).is_err());
    speak(&s, &id, 4, "guard real missing");
    seal(&s, &id, &with(&[1, 3], &[note(4, 3, 0.1)])).unwrap();
    assert_eq!(s.verify(), [""; 0]);

    let entry = s.sealed().remove(0);
    assert_eq!(entry.photos(), [1, 3]);
    let mut left: Vec<_> = fs::read_dir(s.root.join(&id))
        .unwrap()
        .map(|f| f.unwrap().file_name().into_string().unwrap())
        .collect();
    left.sort();
    assert_eq!(
        left,
        ["audio.wav", "note-1.wav", "photo-1.jpg", "photo-3.png"]
    );
    assert!(
        s.add_photo(&id, "me", 1, jpg).is_err(),
        "changed after sealing"
    );
    assert!(s.photo(&entry, 2).is_none() && s.note(&entry, 2).is_none());
    let (path, kind) = s.photo(&entry, 3).unwrap();
    assert_eq!((fs::read(path).unwrap(), kind), (png.into(), "image/png"));

    let back = s.load(&id).unwrap();
    assert_eq!(back.notes.len(), 1);
    assert_eq!(back.notes[0].area, note(4, 3, 0.1).area);
    assert_eq!(back.notes[0].raw, "guard real missing");
    assert_eq!(back.texts(), [(0, "x"), (2, "The guard rail is missing.")]);
    for name in ["audio.wav", "photo-1.jpg", "note-1.wav"] {
        let path = s.root.join(&id).join(name);
        let good = fs::read(&path).unwrap();
        fs::write(&path, b"changed").unwrap();
        assert_eq!((s.verify().len(), s.verify_one(&id).len()), (1, 1));
        fs::remove_file(&path).unwrap();
        assert_eq!(s.verify().len(), 1);
        fs::write(&path, good).unwrap();
    }
    assert_eq!(s.verify(), [""; 0]);
}

#[test]
fn a_changed_log_is_found_and_blocks_sealing() {
    let (dir, s) = store();
    let root = dir.path().join("data");
    let id = sealed(&s, "It was not safe");
    let next = draft(&s, "x");
    let path = root.join("vesdb/payloads.log");
    let good = fs::read(&path).unwrap();
    // As someone would do it who knows the format, with the right checksum
    let forged = |from: &str, to: &str| {
        let mut data = good.clone();
        let mut at = 0;
        while at < data.len() {
            let len = u32::from_be_bytes(data[at..at + 4].try_into().unwrap()) as usize;
            let body = &mut data[at + 8..at + 8 + len];
            if let Some(i) = body.windows(from.len()).position(|w| w == from.as_bytes()) {
                body[i..i + from.len()].copy_from_slice(to.as_bytes());
            }
            let framed = vesdb_store::frames::encode(body);
            data[at..at + 8 + len].copy_from_slice(&framed);
            at += 8 + len;
        }
        data
    };
    for bad in [
        forged("not safe", "now safe"),
        {
            let mut b = good.clone();
            b[60] ^= 1;
            b
        },
        good[..60].to_vec(),
    ] {
        fs::write(&path, bad).unwrap();
        assert!(!s.verify().is_empty(), "the running server did not notice");
        assert!(Store::read(&root).unwrap().problem().is_some());
        fs::write(&path, &good).unwrap();
        assert_eq!(s.verify(), [""; 0]);
    }
    drop(s);
    fs::write(&path, forged("not safe", "now safe")).unwrap();
    let s = Store::open(&root).unwrap();
    assert!(s.problem().is_some() && !s.verify_one(&id).is_empty());
    assert!(seal(&s, &next, &plain("x")).is_err());
    assert!(s.purge(Some(1)).is_err());
    drop(s);
    fs::write(&path, &good).unwrap();
    let s = Store::open(&root).unwrap();
    seal(&s, &next, &plain("x")).unwrap();
    assert_eq!(s.verify(), [""; 0]);
    drop(s);
    // Without its key the log can't be trusted or continued, but the server starts
    fs::remove_file(root.join("vesdb.key")).unwrap();
    assert!(Store::open(&root).unwrap().problem().is_some());
}

/// A power cut can keep any number of a statement's events.
#[test]
fn a_statement_is_sealed_whole_or_not_at_all() {
    let (dir, s) = store();
    let root = dir.path().join("data");
    let first = sealed(&s, "one");
    let log = root.join("vesdb");
    let files = ["events.log", "payloads.log", "receipts.log"];
    let before = files.map(|f| fs::metadata(log.join(f)).unwrap().len() as usize);
    let id = draft(&s, "SECRETWORD");
    let names = [PAGE, "audio.json"];
    let waiting = names.map(|n| fs::read(root.join(&id).join(n)).unwrap());
    seal(&s, &id, &plain("SECRETWORD")).unwrap();
    drop(s);
    let after = files.map(|f| fs::read(log.join(f)).unwrap());
    let mut cuts = 0;
    let mut whole = 0;
    for cut in (before[0]..=after[0].len()).step_by(97) {
        fs::write(log.join(files[0]), &after[0][..cut]).unwrap();
        fs::write(log.join(files[1]), &after[1]).unwrap();
        fs::write(log.join(files[2]), &after[2][..before[2]]).unwrap();
        for (name, data) in names.iter().zip(&waiting) {
            fs::write(root.join(&id).join(name), data).unwrap();
        }
        let s = Store::open(&root).unwrap();
        assert_eq!(s.problem(), None, "cut at {cut}");
        let there = s.sealed().iter().any(|e| e.id == id);
        if there {
            whole += 1;
        } else {
            assert!(!contains(&on_disk(&s), "SECRETWORD"), "words were left");
            seal(&s, &id, &plain("again")).unwrap();
        }
        assert_eq!(s.sealed().len(), 2);
        assert_eq!(s.load(&first).unwrap().corrected, "one");
        assert!(!s.load(&id).unwrap().corrected.is_empty());
        assert_eq!(s.verify(), [""; 0]);
        cuts += 1;
    }
    assert!(cuts > 15 && whole <= 1, "{cuts} {whole}");
}

#[test]
fn old_statements_are_erased_and_the_log_still_verifies() {
    let (dir, s) = store();
    let old = age(&s, &draft(&s, "SECRETWORD"));
    speak(&s, &old, 1, "SECRETNOTE");
    s.add_photo(&old, "me", 1, b"\xff\xd8\xff one").unwrap();
    let work = Work {
        photos: vec![1],
        notes: vec![note(1, 1, 0.1)],
        speaker: "SECRETNAME".into(),
        ..plain("SECRETWORD")
    };
    seal(&s, &old, &work).unwrap();
    let keep = sealed(&s, "keep");
    let forgotten = age(&s, &draft(&s, "forgotten"));
    let waiting = draft(&s, "waiting");

    assert_eq!(s.purge(None).unwrap(), 0);
    assert!(s.root.join(&old).exists() && !s.root.join(&forgotten).exists());
    for word in ["SECRETWORD", "SECRETNOTE", "SECRETNAME"] {
        assert!(contains(&on_disk(&s), word));
    }
    assert_eq!(s.purge(Some(60)).unwrap(), 1);
    for word in ["SECRETWORD", "SECRETNOTE", "SECRETNAME"] {
        assert!(!contains(&on_disk(&s), word), "{word} is still on the disk");
    }
    assert!(!s.root.join(&old).exists() && s.root.join(&waiting).exists());
    drop(s);
    let s = Store::open(&dir.path().join("data")).unwrap();
    assert_eq!(s.verify(), [""; 0]);
    let left: Vec<String> = s.sealed().into_iter().map(|e| e.id).collect();
    assert_eq!(left, [keep]);
    // It can't be sealed again under its old number
    fs::create_dir(s.root.join(&old)).unwrap();
    assert!(seal(&s, &old, &plain("x")).is_err());
    assert_eq!(s.purge(Some(60)).unwrap(), 0);
    assert!(!s.root.join(&old).exists());
}

#[test]
fn commands_read_while_a_server_runs() {
    let (dir, s) = store();
    let root = dir.path().join("data");
    let id = sealed(&s, "one");
    assert!(Store::open(&root).is_err());
    let copy = Store::read(&root).unwrap();
    assert_eq!(copy.load(&id).unwrap().corrected, "one");
    assert_eq!((copy.verify(), copy.head()), (vec![], s.head()));
    drop(copy);
    sealed(&s, "two");
    let copies = |s: &Store| {
        let names = fs::read_dir(&s.root).unwrap();
        names
            .filter(|n| {
                let name = n.as_ref().unwrap().file_name();
                name.to_string_lossy().starts_with("copy-")
            })
            .count()
    };
    assert_eq!(copies(&s), 0, "a copy with words was left behind");
    // One that was killed
    std::mem::forget(Copy::new(&root).unwrap());
    drop(s);
    assert_eq!(copies(&Store::open(&root).unwrap()), 0);
}

#[test]
fn moves_statements_from_the_old_ledger() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("data");
    let (one, two, gone) = (
        "20261228-0000000a",
        "20261228-0000000b",
        "20261001-0000000c",
    );
    let record = json!({ "id": one, "speaker": "A", "reviewer": "B", "seconds": 3.0,
        "sealed_at": "2026-12-28T10:00:00+05:30", "model": "nano", "language": "en",
        "recording_consent": true, "notices": [], "icam_draft": [],
        "words": [{ "start_ms": 1, "end_ms": 2, "text": "it" }] })
    .to_string();
    let files: [(&str, &[u8]); 4] = [
        ("audio.wav", b"voice"),
        ("raw.txt", b"it fell"),
        ("corrected.txt", b"It fell."),
        ("record.json", record.as_bytes()),
    ];
    for id in [one, two] {
        fs::create_dir_all(root.join(id)).unwrap();
        for (name, data) in files {
            fs::write(root.join(id).join(name), data).unwrap();
        }
    }
    let good = old_ledger(&[
        ("sealed", gone, &files),
        ("sealed", one, &files),
        ("purged", gone, &[]),
        ("sealed", two, &files),
    ]);
    // Changed before the move: this must still show afterwards
    fs::write(root.join(two).join("corrected.txt"), "It rose.").unwrap();

    fs::write(root.join(OLD_LEDGER), good.replace("audio", "audiO")).unwrap();
    let s = Store::open(&root).unwrap();
    assert!(s.problem().unwrap().contains("old ledger"));
    drop(s);

    fs::write(root.join(OLD_LEDGER), &good).unwrap();
    let mut head = None;
    for _ in 0..2 {
        let s = Store::open(&root).unwrap();
        assert_eq!(s.problem(), None);
        assert_eq!(s.sealed().len(), 2);
        let back = s.load(one).unwrap();
        assert_eq!(
            (back.raw.as_str(), back.corrected.as_str()),
            ("it fell", "It fell.")
        );
        assert_eq!((back.words.len(), back.record.speaker.as_str()), (1, "A"));
        assert!(back.record.old_ledger_hash.is_some());
        assert_eq!(s.verify_one(one), [""; 0]);
        assert_eq!(s.verify().len(), 1, "the old change is hidden");
        fs::create_dir_all(root.join(gone)).unwrap();
        assert!(seal(&s, gone, &plain("x")).is_err());
        let now = s.head();
        assert_eq!(*head.get_or_insert(now.clone()), now, "moved twice");
    }
}

#[test]
fn a_draft_is_kept_for_its_owner() {
    let (dir, s) = store();
    let id = draft(&s, "it fell");
    s.create("me", "page").unwrap(); // nothing arrived
    s.add_photo(&id, "me", 2, b"\xff\xd8\xff one").unwrap();
    let work = Work {
        photos: vec![2],
        speaker: "J".into(),
        ..plain("It fell.")
    };
    s.save(&id, "me", "page", work.clone()).unwrap();
    for bad in [vec![2, 2], vec![0], vec![11]] {
        let photos = Work {
            photos: bad,
            ..plain("x")
        };
        assert!(s.save(&id, "me", "page", photos).is_err());
    }
    drop(s);
    let s = Store::open(&dir.path().join("data")).unwrap();
    let list = s.drafts("me").unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!((list[0].speaker.as_str(), list[0].photos), ("J", 1));
    assert_eq!(s.spoken(&id, "me", 0).unwrap().unwrap().raw, "it fell");

    // Nobody else
    assert!(s.drafts("you").unwrap().is_empty());
    assert!(s.open_draft(&id, "you", "p").is_err());
    assert!(s.recording(&id, "you", 0).is_err());
    assert!(s.draft_photo(&id, "you", 2).is_err());
    assert!(s.save(&id, "you", "page", work.clone()).is_err());
    assert!(s.discard(&id, "you").is_err());

    // Opened in another page: the old one can't overwrite or seal it
    let page = s.open_draft(&id, "me", "second").unwrap();
    assert_eq!(page.work.text, "It fell.");
    assert!(s.save(&id, "me", "page", plain("old")).is_err());
    assert!(seal(&s, &id, &work).is_err());
    s.save(&id, "me", "second", work).unwrap();
    s.discard(&id, "me").unwrap();
    assert!(s.drafts("me").unwrap().is_empty() && !s.root.join(&id).exists());
}
