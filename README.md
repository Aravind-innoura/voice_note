# Voice Note

Spoken incident statements for industrial sites. Someone records what happened on a
tablet, with photos if they help. The machine writes it down, a person corrects it
against the recording and signs it, and the result is sealed so that any later change
shows. Past statements, recordings and photos can be searched by what happened or with
a photo.

It is one Rust program that runs on a CPU, next to other work. No GPU and no cloud:
nothing leaves the machine once a model is downloaded.

**[User guide](docs/user-guide.md)**: how to take a statement, search, and look after the
box.

| 1. Add photos and record | 2. Correct the words that matter most |
| --- | --- |
| <img src="docs/images/photos.png" width="400" alt="Two photos added to a statement"><br><img src="docs/images/recording.png" width="400" alt="Recording a statement"> | <img src="docs/images/correct.png" width="400" alt="The text with negations, numbers, equipment and places highlighted"> |
| **3. Sign and seal** | **4. Find it again** |
| <img src="docs/images/seal.png" width="400" alt="Names of the speaker and the person who checked"><br><img src="docs/images/sealed.png" width="400" alt="A sealed statement and the list of statements"> | <img src="docs/images/search.png" width="400" alt="Search results with the passage, the recording and the photo"> |

The people, incidents and pictures in the screenshots are invented.

## Try it

You need Rust 1.99 or newer, a C++ compiler and CMake. The first build takes about 10
minutes on 2 cores.

```sh
git clone https://github.com/dhaneshkk/voice_note
cd voice_note
cargo build --release
target/release/voice-note download nano    # 530 MB, once
target/release/voice-note download search  # 480 MB, once, to search (optional)
target/release/voice-note serve
```

Then open http://127.0.0.1:8080 in a browser. To look at the pages without the
download, skip that step and run `target/release/voice-note serve --model demo`. It
shows a fixed example text, not what you say.

## Install on an edge box

On Linux with systemd, as root:

```sh
packaging/install.sh            # or: packaging/install.sh nano accurate search
```

It starts at boot and tablets can open `https://<address>:8443`. The installer prints
the access code they need. It also makes a self-signed certificate, so browsers warn
once; put your own in `/etc/voice-note` to avoid that. Settings are in
`/etc/voice-note/config`. Run the installer again to update.

**Builds move between machines.** They need a CPU with AVX2 (Intel and AMD since about
2015), not the exact CPU of the build machine. On ARM, build on the box itself and set
`TRANSCRIBE_CMAKE_ARGS=-DGGML_NATIVE=ON`, or it will be slow.

**Measure it on the box**, while its other work runs. The file must be a 16 kHz mono
WAV:

```sh
voice-note benchmark clip.wav --models /var/lib/voice-note/models --threads 2
```

## Models

| Name | Model | Download | Engine memory |
| --- | --- | --- | --- |
| `nano` | Cohere Transcribe 2 Nano | 0.5 GB | 0.9 GB |
| `accurate` | Cohere Transcribe 2 | 2.4 GB | about 2.7 GB |

The app is for English only. Both models are Apache 2.0. Downloads are pinned to a revision and checked with SHA-256. With
both installed, the tablet offers the choice. Only one is in memory at a time.

## Search

`/search` looks in the sealed statements and photos. Each result shows the passage, the
photos and the recording, which starts at that passage.

| Question | How it is answered |
| --- | --- |
| "man dropped off some steps" | Statements by meaning: [FastTextEmbed](https://github.com/dhaneshkk/fasttextembed) (bge-small-en) and [zvec](https://github.com/alibaba/zvec) |
| GD-207, also as GD207 | Statements with that tag |
| "worker on a yellow ladder" | Photos by what they show: SigLIP 2 |
| A photo | Photos that look like it |

Measured on small sets, so test it with your own: the right statement was among the
first 3 for 16 of 16 questions (first for 11), and the right photo for 13 of 13 (first
for 10, out of 26 real site photos). It can't tell "gas leak" from "no gas leak", so a
person must read the results.

A question takes about 0.2 s, or 3 s when the models were not in memory. Each photo
takes about 0.6 s to add, in the background. Search runs in its own process with up to
1.3 GB of memory, freed after 10 idle minutes. Its index, `search-1` in the data folder,
is made from the statements: it is not evidence, needs no backup, and is made again if
it is damaged. The page is made with [Topcoat](https://github.com/tokio-rs/topcoat),
inside the same server.

## When things go wrong

| What happens | What the program does |
| --- | --- |
| The speech engine crashes | It runs in its own process. The server starts a new one and tries the recording again, once |
| The engine hangs | It is stopped after 60 s plus 10 times the length of the recording. The rest of the server keeps working |
| Memory runs out | The system ends the speech engine before anything else |
| Search crashes or hangs | It also has its own process. Recording and sealing go on |
| The server crashes or hangs | systemd starts it again, for ever. Tablets stay logged in, and a statement being corrected can still be sealed |
| Power is lost while sealing | The unfinished ledger line is set aside at the next start. A sealed statement was already on disk |
| Nobody speaks | Speech models invent text in silence. Only parts with speech reach the model, and the tablet says which parts were left out |

The engine runs at low priority on 2 cores and frees its memory after 10 idle minutes.
`/healthz` is for monitoring.

## Evidence

Each statement keeps the recording, the photos, the machine's text, the corrected text and the
record. `ledger.jsonl` chains their SHA-256 hashes. Every file is checked at the start
and once a day, and on demand:

```sh
voice-note verify --data /var/lib/voice-note/statements
```

`proofs/evidence_chain.lean` proves that two ledgers with the same head hash are the
same ledger, if nobody can find a SHA-256 collision. What this does **not** cover:

- Someone who controls the machine can remove the newest entries or write a whole new
  chain. Copy the head hash that `verify` prints to another system, regularly.
- The names of the speaker and the reviewer are typed, not proven.
- The machine's clock is trusted.

The ledger never holds words, voice or photos, so old content can be deleted while the chain
still verifies. That is off until you set `VOICE_NOTE_RETENTION_DAYS`. Recordings that
were never sealed are always deleted after 7 days. Deleted statements leave the search
index within about a minute while the server runs, or else after its next start.

Voice recordings are personal data. The page asks for the speaker's agreement, but
check the rules that apply to your site.

## Accuracy

`voice-note metrics` compares the machine's text with what people corrected, for each
model: word error rate, mistakes in critical words, and whether the
highlighted words were the wrong ones (Matthews correlation coefficient).

Negations, numbers, equipment and places are highlighted. Add the site's own names with
`VOICE_NOTE_TERMS`. The ICAM draft only sorts the speaker's sentences by keyword: it
is not a finding.

## API

`POST /v1/chat/completions` takes one `input_audio` part with a base64 WAV file and
answers in the OpenAI format. `model` is a name from the table. With the model `search`, send a question as text: the answer
quotes the statements that were found, word for word. Off this machine, send the access code as the API key.
Nothing is stored.

## Development

```sh
cargo test --no-default-features    # fast: demo engine, crashes and hangs included
tests/speech.sh                     # the real engine, needs the nano model
tests/search.py                     # the real search, needs the search models
```

Native code only runs in child processes: `src/worker.rs` for speech, looked after by
`src/engine.rs`, and `src/index.rs` for search, looked after by `src/search.rs`. The
search page is in `src/pages.rs`, and `src/store.rs` holds the evidence. Don't apply `cargo clippy --fix` to
`check_line` in `store.rs`: it compares the exact text of a ledger line.

`tests/jfk.wav` is from John F. Kennedy's 1961 inaugural address, in the public domain.
