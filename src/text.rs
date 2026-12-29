//! What the app does with a transcript: words that must be checked, the ICAM draft
//! and the accuracy figures. Nothing here changes or adds a word.

use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::LazyLock;

/// A word with its time in the recording.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Word {
    pub start_ms: i64,
    pub end_ms: i64,
    pub text: String,
}

/// A span of the text that must be checked. Positions are in bytes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Flag {
    pub start: usize,
    pub end: usize,
    pub kind: &'static str,
}

pub const KINDS: [&str; 4] = ["negation", "number", "equipment", "place"];

const NUMBERS: &str = "zero one two three four five six seven eight nine ten eleven twelve \
    thirteen fourteen fifteen sixteen seventeen eighteen nineteen twenty thirty forty fifty \
    sixty seventy eighty ninety hundred thousand half quarter";
const EQUIPMENT: &str = "valve,pump,crane,hoist,sling,shackle,winch,derrick,BOP,\
    blowout preventer,harness,lanyard,ladder,scaffold,forklift,drill pipe,tongs,top drive,\
    gas detector,generator,compressor,breaker,handrail,grinder,hose,tank,flange";
const PLACES: &str = "rig floor,drill floor,mud room,shaker room,pump room,pipe deck,\
    monkey board,cellar deck,main deck,upper deck,lower deck,helideck,workshop,engine room,\
    moon pool,control room,port side,starboard,north,south,east,west";

/// Finds the words where one mistake changes the meaning. Negations and digits in
/// English, Hindi and Arabic; the rest in English only.
pub struct Flagger {
    rules: Vec<(&'static str, Regex)>,
}

fn any_of(words: &[String], plural: &str) -> Regex {
    let mut words: Vec<&String> = words.iter().collect();
    words.sort_by_key(|w| std::cmp::Reverse(w.len()));
    let list: Vec<String> = words
        .iter()
        .map(|w| {
            let parts: Vec<String> = w.split_whitespace().map(regex::escape).collect();
            parts.join(r"\s+")
        })
        .collect();
    Regex::new(&format!(r"(?i)\b(?:{}){plural}\b", list.join("|"))).expect("escaped words")
}

impl Flagger {
    /// `terms` is an optional file with the site's own names, one per line, such as
    /// `equipment: top drive` or `place: jack house 2`.
    pub fn new(terms: Option<&Path>) -> anyhow::Result<Self> {
        let split = |s: &str| {
            s.split(',')
                .map(|w| w.trim().to_string())
                .collect::<Vec<_>>()
        };
        let (mut equipment, mut places) = (split(EQUIPMENT), split(PLACES));
        if let Some(path) = terms {
            let text = std::fs::read_to_string(path)
                .map_err(|e| anyhow::anyhow!("can't read {}: {e}", path.display()))?;
            for (n, line) in text.lines().enumerate() {
                let line = line.trim();
                if line.is_empty() || line.starts_with('#') {
                    continue;
                }
                match line.split_once(':').map(|(k, v)| (k.trim(), v.trim())) {
                    Some(("equipment", v)) if !v.is_empty() => equipment.push(v.to_string()),
                    Some(("place", v)) if !v.is_empty() => places.push(v.to_string()),
                    _ => anyhow::bail!(
                        "{} line {}: write 'equipment: name' or 'place: name'",
                        path.display(),
                        n + 1
                    ),
                }
            }
        }
        let numbers: Vec<String> = NUMBERS.split_whitespace().map(String::from).collect();
        let re = |s: &str| Regex::new(s).expect("fixed pattern");
        Ok(Self {
            rules: vec![
                (
                    "negation",
                    re(
                        r"(?i)\b(?:no|not|never|none|nobody|nothing|nowhere|neither|nor|without|cannot|\w+n['’]t|नहीं|नही|न|ना|मत|बिना|لا|لم|لن|ليس|ليست|دون|بدون)\b",
                    ),
                ),
                ("equipment", re(r"\b[A-Z]{1,5}-?[0-9]{1,5}[A-Z]?\b")),
                ("number", re(r"\b\p{Nd}+(?:[.,:٫]\p{Nd}+)*\w*")),
                ("number", any_of(&numbers, "")),
                ("equipment", any_of(&equipment, "s?")),
                ("place", any_of(&places, "")),
            ],
        })
    }

    pub fn find(&self, text: &str) -> Vec<Flag> {
        let mut all: Vec<Flag> = self
            .rules
            .iter()
            .flat_map(|(kind, re)| {
                re.find_iter(text).map(|m| Flag {
                    start: m.start(),
                    end: m.end(),
                    kind,
                })
            })
            .collect();
        all.sort_by_key(|f| (f.start, std::cmp::Reverse(f.end)));
        let mut end = 0;
        all.retain(|f| {
            let keep = f.start >= end;
            if keep {
                end = f.end;
            }
            keep
        });
        all
    }

    /// Normalised words, each with the kind of flag it falls in.
    fn tokens(&self, text: &str) -> Vec<(String, Option<&'static str>)> {
        let flags = self.find(text);
        spans(text)
            .into_iter()
            .filter_map(|(a, b)| {
                let word = normal(&text[a..b]);
                let kind = flags
                    .iter()
                    .find(|f| f.start < b && f.end > a)
                    .map(|f| f.kind);
                (!word.is_empty()).then_some((word, kind))
            })
            .collect()
    }

    /// When each flagged word was spoken. The text may have been edited, so its words
    /// are first aligned with the machine's.
    pub fn times(&self, text: &str, flags: &[Flag], words: &[Word]) -> Vec<Option<(i64, i64)>> {
        if words.is_empty() {
            return vec![None; flags.len()];
        }
        let spans = spans(text);
        let machine: Vec<String> = words.iter().map(|w| normal(&w.text)).collect();
        let edited: Vec<String> = spans.iter().map(|&(a, b)| normal(&text[a..b])).collect();
        let time_of: HashMap<usize, &Word> = align(&machine, &edited)
            .into_iter()
            .filter_map(|(i, j)| Some((j?, &words[i?])))
            .collect();
        flags
            .iter()
            .map(|f| {
                let mut hit = spans
                    .iter()
                    .enumerate()
                    .filter(|(_, (a, b))| *a < f.end && *b > f.start)
                    .filter_map(|(j, _)| time_of.get(&j));
                let first = hit.next()?;
                Some((first.start_ms, hit.next_back().unwrap_or(first).end_ms))
            })
            .collect()
    }

    /// Accuracy of machine text against the corrected text, over (machine, corrected)
    /// pairs. This assumes that people fixed every mistake, so it is a lower bound.
    pub fn measure<'a>(&self, pairs: impl IntoIterator<Item = (&'a str, &'a str)>) -> Metrics {
        let mut m = Metrics::default();
        for kind in KINDS {
            m.critical.insert(kind, Critical::default());
        }
        let mut edits = 0u64;
        for (machine, corrected) in pairs {
            m.statements += 1;
            let (raw, good) = (self.tokens(machine), self.tokens(corrected));
            m.words += good.len() as u64;
            let words = |t: &[(String, _)]| t.iter().map(|w| w.0.clone()).collect::<Vec<_>>();
            for (i, j) in align(&words(&raw), &words(&good)) {
                let wrong = match (i, j) {
                    (Some(i), Some(j)) => raw[i].0 != good[j].0,
                    _ => true,
                };
                edits += u64::from(wrong);
                let kind = j.and_then(|j| good[j].1);
                let raw_kind = i.and_then(|i| raw[i].1);
                if let Some(c) = kind.and_then(|k| m.critical.get_mut(k)) {
                    c.spoken += 1;
                    c.wrong += u64::from(wrong);
                } else if let (true, Some(k)) = (wrong, raw_kind) {
                    // The machine invented it
                    m.critical.get_mut(k).expect("every kind is present").wrong += 1;
                }
                let h = &mut m.highlights;
                match (i.is_some(), raw_kind.is_some(), wrong) {
                    (false, ..) => m.words_missed_by_machine += 1,
                    (_, true, true) => h.true_positive += 1,
                    (_, true, false) => h.false_positive += 1,
                    (_, false, true) => h.false_negative += 1,
                    (_, false, false) => h.true_negative += 1,
                }
            }
        }
        m.word_error_rate = (m.words > 0).then_some(edits as f64 / m.words as f64);
        m.highlight_mcc = m.highlights.mcc();
        m
    }
}

#[derive(Debug, Default, Serialize, PartialEq)]
pub struct Critical {
    pub spoken: u64,
    pub wrong: u64,
}

/// Do the highlighted words match the words that people really had to change?
#[derive(Debug, Default, Serialize, PartialEq)]
pub struct Highlights {
    pub true_positive: u64,
    pub false_positive: u64,
    pub false_negative: u64,
    pub true_negative: u64,
}

impl Highlights {
    /// Matthews correlation coefficient, or None while it is undefined.
    fn mcc(&self) -> Option<f64> {
        let [tp, fp, fnn, tn] = [
            self.true_positive,
            self.false_positive,
            self.false_negative,
            self.true_negative,
        ]
        .map(|v| v as f64);
        let d = (tp + fp) * (tp + fnn) * (tn + fp) * (tn + fnn);
        (d > 0.0).then(|| (tp * tn - fp * fnn) / d.sqrt())
    }
}

#[derive(Debug, Default, Serialize)]
pub struct Metrics {
    pub statements: u64,
    pub words: u64,
    pub word_error_rate: Option<f64>,
    pub critical: BTreeMap<&'static str, Critical>,
    pub words_missed_by_machine: u64,
    pub highlights: Highlights,
    pub highlight_mcc: Option<f64>,
}

/// Byte spans of the words, split at white space.
fn spans(text: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut start = None;
    for (i, c) in text.char_indices() {
        match (c.is_whitespace(), start) {
            (false, None) => start = Some(i),
            (true, Some(s)) => {
                out.push((s, i));
                start = None;
            }
            _ => {}
        }
    }
    out.extend(start.map(|s| (s, text.len())));
    out
}

fn normal(word: &str) -> String {
    word.to_lowercase()
        .replace('’', "'")
        .trim_matches(|c: char| !c.is_alphanumeric())
        .to_string()
}

/// Minimum edit alignment: pairs of positions, None where a word has no partner.
fn align(a: &[String], b: &[String]) -> Vec<(Option<usize>, Option<usize>)> {
    let width = b.len() + 1;
    let mut d = vec![0u32; (a.len() + 1) * width];
    for i in 0..=a.len() {
        for j in 0..=b.len() {
            d[i * width + j] = if i == 0 || j == 0 {
                (i + j) as u32
            } else {
                let change = u32::from(a[i - 1] != b[j - 1]);
                (d[(i - 1) * width + j - 1] + change)
                    .min(d[(i - 1) * width + j] + 1)
                    .min(d[i * width + j - 1] + 1)
            };
        }
    }
    let (mut i, mut j, mut out) = (a.len(), b.len(), Vec::new());
    while i > 0 || j > 0 {
        let here = d[i * width + j];
        if i > 0 && j > 0 && here == d[(i - 1) * width + j - 1] + u32::from(a[i - 1] != b[j - 1]) {
            i -= 1;
            j -= 1;
            out.push((Some(i), Some(j)));
        } else if i > 0 && here == d[(i - 1) * width + j] + 1 {
            i -= 1;
            out.push((Some(i), None));
        } else {
            j -= 1;
            out.push((None, Some(j)));
        }
    }
    out.reverse();
    out
}

/// Word by word: (machine, corrected), None where one of them has nothing.
pub fn diff<'a>(raw: &'a str, corrected: &'a str) -> Vec<(Option<&'a str>, Option<&'a str>)> {
    let a: Vec<String> = raw.split_whitespace().map(String::from).collect();
    let b: Vec<String> = corrected.split_whitespace().map(String::from).collect();
    let word = |text: &'a str| text.split_whitespace().collect::<Vec<_>>();
    let (x, y) = (word(raw), word(corrected));
    align(&a, &b)
        .into_iter()
        .map(|(i, j)| (i.map(|i| x[i]), j.map(|j| y[j])))
        .collect()
}

/// True if the same words come four times in a row, the usual sign that a speech
/// model got stuck and is inventing text.
#[cfg_attr(not(feature = "speech"), allow(dead_code))]
pub fn repeats(text: &str) -> bool {
    let words: Vec<String> = text.split_whitespace().map(normal).collect();
    (1..=8).any(|n| {
        words
            .windows(n * 4)
            .any(|w| (n..n * 4).all(|i| w[i] == w[i - n]) && w.iter().any(|x| !x.is_empty()))
    })
}

static ICAM: LazyLock<Vec<(&'static str, Regex)>> = LazyLock::new(|| {
    [
        (
            "Absent or failed defences",
            r"guards?|barriers?|barricades?|alarms?|permits?|PPE|helmets?|gloves|harness|interlocks?|lock(?:ed)?[ -]?out|isolat\w+|inspect\w+|detectors?|handrails?|warning|signs?",
        ),
        (
            "Individual or team actions",
            r"(?:I|we|he|she|they|supervisor|operator|crew|banksman|rigger)\s+(?:\w+\s+){0,2}?(?:forgot|removed|opened|closed|climbed|lifted|stepped|slipped|started|stopped|called|told|used|walked|pulled|pushed|reached|entered|left|signalled|signaled|dropped)",
        ),
        (
            "Task or environmental conditions",
            r"wind\w*|rain\w*|wet|dark|lighting|noise|noisy|hot|heat|dust\w*|slippery|oil|visibility|night|tired|hurry|rush\w*|confined|congested",
        ),
        (
            "Organisational factors",
            r"training|trained|procedures?|short[ -]staffed|understaffed|maintenance|overdue|schedule|pressure|handover|toolbox|briefing|risk assessment|JSA|spare parts?",
        ),
    ]
    .map(|(name, words)| {
        (name, Regex::new(&format!(r"(?i)\b(?:{words})\b")).expect("fixed pattern"))
    })
    .into()
});

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Group {
    pub name: String,
    pub sentences: Vec<String>,
}

/// Sort the speaker's own sentences under the ICAM headings by keyword.
pub fn icam_draft(text: &str) -> Vec<Group> {
    let sentences = sentences(text);
    let mut out: Vec<Group> = ICAM
        .iter()
        .map(|(name, re)| Group {
            name: name.to_string(),
            sentences: sentences
                .iter()
                .filter(|s| re.is_match(s))
                .cloned()
                .collect(),
        })
        .collect();
    out.push(Group {
        name: "Not grouped".into(),
        sentences: sentences
            .into_iter()
            .filter(|s| !ICAM.iter().any(|(_, re)| re.is_match(s)))
            .collect(),
    });
    out
}

/// Split a statement into passages of a few sentences for search: byte spans of about
/// 35 words at most, unless one sentence is longer. Short enough to start the
/// recording near the words that were found.
pub fn passages(text: &str) -> Vec<(usize, usize)> {
    let mut out: Vec<(usize, usize)> = Vec::new();
    let mut words = 0;
    let mut at = 0;
    for s in sentences(text) {
        let start = at + text[at..].find(&s).expect("sentences come from the text");
        at = start + s.len();
        let n = s.split_whitespace().count();
        match out.last_mut() {
            Some(last) if words + n <= 35 => {
                last.1 = at;
                words += n;
            }
            _ => {
                out.push((start, at));
                words = n;
            }
        }
    }
    out
}

fn sentences(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut now = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        now.push(c);
        // Full stops, and the Arabic question mark and the Hindi danda
        let stop = matches!(c, '.' | '!' | '?' | '\u{61f}' | '\u{964}');
        if c == '\n' || (stop && chars.peek().is_none_or(|n| n.is_whitespace())) {
            out.push(std::mem::take(&mut now));
        }
    }
    out.push(now);
    out.iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flagger() -> Flagger {
        Flagger::new(None).unwrap()
    }

    fn kinds(text: &str) -> Vec<(String, &'static str)> {
        let flags = flagger().find(text);
        flags
            .iter()
            .map(|f| (text[f.start..f.end].to_string(), f.kind))
            .collect()
    }

    fn word(start_ms: i64, end_ms: i64, text: &str) -> Word {
        Word {
            start_ms,
            end_ms,
            text: text.into(),
        }
    }

    #[test]
    fn passages_cover_every_sentence() {
        let one = "It fell. ".repeat(50);
        let text = format!("  {one}\nगिर गया। {}", "word ".repeat(100));
        let p = passages(&text);
        assert_eq!(p.len(), 4, "{p:?}");
        let joined: String = p.iter().map(|&(a, b)| &text[a..b]).collect();
        let bare = |s: &str| s.split_whitespace().collect::<String>();
        assert_eq!(bare(&joined), bare(&text));
        assert!(passages(" ").is_empty());
    }

    #[test]
    fn finds_critical_words() {
        let want = [
            ("wasn’t", "negation"),
            ("14:20", "number"),
            ("V-203", "equipment"),
            ("rig floor", "place"),
            ("two", "number"),
            ("cranes", "equipment"),
            ("no", "negation"),
        ];
        let text = "It wasn’t locked at 14:20 near V-203 on the rig floor, two cranes, no gas.";
        assert_eq!(kinds(text), want.map(|(a, b)| (a.to_string(), b)));
        assert!(kinds("Another notable note.").is_empty());
    }

    #[test]
    fn finds_hindi_and_arabic_negations() {
        assert_eq!(
            kinds("किसी को चोट नहीं लगी। १४:२० बजे"),
            [("नहीं".into(), "negation"), ("१४:२०".into(), "number")]
        );
        assert_eq!(kinds("لم يصب أحد بأذى"), [("لم".into(), "negation")]);
        assert!(kinds("नाम मतलब बनाना ولم").is_empty());
    }

    #[test]
    fn site_names_are_added() {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(
            &file,
            "# ours\nplace: jack house 2\nequipment: iron roughneck\n",
        )
        .unwrap();
        let f = Flagger::new(Some(file.path())).unwrap();
        let text = "The iron roughneck in Jack House 2";
        let found: Vec<&str> = f.find(text).iter().map(|f| &text[f.start..f.end]).collect();
        assert_eq!(found, ["iron roughneck", "Jack House 2"]);
        std::fs::write(&file, "tool: hammer\n").unwrap();
        assert!(Flagger::new(Some(file.path())).is_err());
    }

    #[test]
    fn times_follow_edits() {
        let f = flagger();
        let words = [
            word(0, 300, "The"),
            word(300, 700, "valve"),
            word(700, 900, "was"),
            word(900, 1200, "now"),
            word(1200, 1600, "open."),
        ];
        let text = "At noon the valve was not open.";
        let flags = f.find(text);
        assert_eq!(
            f.times(text, &flags, &words),
            [Some((300, 700)), Some((900, 1200))]
        );
        assert_eq!(f.times(text, &flags, &[]), [None, None]);
    }

    #[test]
    fn measures_accuracy() {
        let f = flagger();
        let m = f.measure([(
            "The valve was now open at ten.",
            "The valve was not open at ten.",
        )]);
        assert!((m.word_error_rate.unwrap() - 1.0 / 7.0).abs() < 1e-9);
        assert_eq!(
            m.critical["negation"],
            Critical {
                spoken: 1,
                wrong: 1
            }
        );
        assert_eq!(
            m.critical["number"],
            Critical {
                spoken: 1,
                wrong: 0
            }
        );
        assert_eq!(
            m.highlights,
            Highlights {
                true_positive: 0,
                false_positive: 2,
                false_negative: 1,
                true_negative: 4
            }
        );
        assert!((m.highlight_mcc.unwrap() + 2.0 / 60f64.sqrt()).abs() < 1e-9);
        assert_eq!(f.measure([]).word_error_rate, None);
        let same = f.measure([("All fine.", "All fine!")]);
        assert_eq!(
            (same.word_error_rate, same.highlight_mcc),
            (Some(0.0), None)
        );
        let shifted = f.measure([("a b c", "b c d")]);
        assert!((shifted.word_error_rate.unwrap() - 2.0 / 3.0).abs() < 1e-9);
    }

    #[test]
    fn draft_has_only_spoken_sentences() {
        let text = crate::worker::DEMO_TEXT;
        let draft = icam_draft(text);
        for s in draft.iter().flat_map(|g| &g.sentences) {
            assert!(text.contains(s.as_str()));
        }
        for s in sentences(text) {
            assert!(
                draft.iter().any(|g| g.sentences.contains(&s)),
                "{s} is missing"
            );
        }
        assert!(
            draft[0]
                .sentences
                .contains(&"The sling was not inspected before the lift.".into())
        );
        assert_eq!(
            sentences("It was 3.5 m. गिर गया। हाँ"),
            ["It was 3.5 m.", "गिर गया।", "हाँ"]
        );
    }

    #[test]
    fn finds_stuck_text() {
        assert!(repeats("And then we have the, the, the, the, the."));
        assert!(repeats(&"I'm gonna go ahead and do this. ".repeat(4)));
        assert!(!repeats(
            "I don't know. I don't know. I don't know. What's happening?"
        ));
        assert!(!repeats(""));
    }
}
