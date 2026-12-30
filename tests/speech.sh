#!/bin/sh
# Checks the real speech engine on real speech. Needs the nano model in ./models.
# Usage: tests/speech.sh [program]
set -eu
cd "$(dirname "$0")/.."
program=${1:-target/release/voice-note}
work=$(mktemp -d)
server=
trap '[ -z "$server" ] || kill $server 2>/dev/null; rm -rf "$work"' EXIT
fail() { echo "FAIL: $1"; cat "$work"/*.txt "$work/log"; exit 1; }

"$program" benchmark tests/jfk.wav --idle-minutes 0 >"$work/clear.txt" 2>"$work/log"
grep -q "ask not what your country can do for you, ask what you can do for your country" "$work/clear.txt" ||
    fail "clear speech is wrong"
echo "ok: clear speech"

# 11 s of speech, then 40 s of a loud hum: the model would invent text for it
python3 - "$work/hum.wav" <<'P'
import array, math, sys, wave
speech = wave.open("tests/jfk.wav").readframes(10**9)
hum = array.array("h", (int(3000 * math.sin(i * .04)) for i in range(40 * 16000))).tobytes()
with wave.open(sys.argv[1], "wb") as w:
    w.setparams((1, 2, 16000, 0, "NONE", ""))
    w.writeframes(speech + hum)
P
"$program" benchmark "$work/hum.wav" --idle-minutes 0 >"$work/hum.txt" 2>"$work/log"
[ "$(sed -n 1p "$work/hum.txt")" = "$(sed -n 1p "$work/clear.txt")" ] || fail "text was invented"
grep -q "No speech was found from 0:1" "$work/hum.txt" || fail "the silent part was not reported"
echo "ok: nothing invented without speech"

# Kill the engine in the middle of its work
"$program" serve --listen 127.0.0.1:0 --data "$work/data" >"$work/server.txt" 2>"$work/log" &
server=$!
for _ in 1 2 3 4 5 6 7 8 9 10; do grep -q Open "$work/server.txt" && break; sleep 1; done
url=$(awk '/Open/ { print $2 }' "$work/server.txt")
post() { curl -sS -m 120 -H "X-Statement: 1" "$@"; }
send() {
    id=$(post -d '{"writer":"w"}' "$url/api/drafts" | sed 's/.*"id":"\([^"]*\)".*/\1/')
    post --data-binary @tests/jfk.wav "$url/api/drafts/$id/recordings/0" >/dev/null
    post -X POST "$url/api/drafts/$id/recordings/0/text"
}
send >"$work/first.txt"
send >"$work/killed.txt" &
request=$!
sleep 0.5
pkill -9 -P $server || fail "no engine process to kill"
wait $request
grep -q "ask not" "$work/killed.txt" || fail "a killed engine lost the statement"
curl -sS "$url/healthz" | grep -q '"speech_engine_failures":1' || fail "the crash was not counted"
echo "ok: survives a killed engine"
