#!/usr/bin/env python3
"""Checks search with the real models: words, meaning, photos, a killed process, a
damaged index and deletion. Needs `voice-note download search`.
Usage: tests/search.py [program]"""

import base64, json, os, re, shutil, signal, struct, subprocess, sys, tempfile, time
import urllib.error, urllib.parse, urllib.request, zlib
from datetime import date, timedelta

os.chdir(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
PROGRAM = os.path.abspath(sys.argv[1] if len(sys.argv) > 1 else "target/release/voice-note")
WORK = tempfile.mkdtemp()
DATA = os.path.join(WORK, "data")
INDEX = os.path.join(DATA, "search-1")
RED, BLUE, GREEN, WHITE = (220, 30, 30), (30, 60, 220), (30, 160, 60), (255, 255, 255)


def picture(inside, color, size=200):
    rows = b"".join(
        b"\0" + b"".join(bytes(color if inside(x - size / 2, y - size / 2) else WHITE) for x in range(size))
        for y in range(size)
    )
    part = lambda kind, data: (
        struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))
    )
    head = struct.pack(">IIBBBBB", size, size, 8, 2, 0, 0, 0)
    return b"\x89PNG\r\n\x1a\n" + part(b"IHDR", head) + part(b"IDAT", zlib.compress(rows)) + part(b"IEND", b"")


circle = lambda x, y: x * x + y * y < 70 * 70
square = lambda x, y: abs(x) < 65 and abs(y) < 65
triangle = lambda x, y: -60 < y < 60 and abs(x) < (y + 60) / 2


def start():
    p = subprocess.Popen(
        [PROGRAM, "serve", "--model", "demo", "--listen", "127.0.0.1:0", "--data", DATA],
        stdout=subprocess.PIPE, text=True,
    )
    return p, p.stdout.readline().split()[1]


def call(path, body=None, kind="application/json", headers={"X-Statement": "1"}):
    if isinstance(body, dict):
        body = json.dumps(body).encode()
    r = urllib.request.Request(url + path, body, {"Content-Type": kind, **headers})
    try:
        with urllib.request.urlopen(r, timeout=120) as answer:
            return answer.status, answer.read()
    except urllib.error.HTTPError as e:
        return e.code, e.read()


def seal(text, photos=()):
    data = struct.pack("<48000h", *(((i * 37) % 200 - 100) * 60 for i in range(48000)))
    wav = b"RIFF\0\0\0\0WAVEfmt " + struct.pack("<IHHIIHH", 16, 1, 1, 16000, 32000, 2, 16)
    wav += b"data" + struct.pack("<I", len(data)) + data
    new = json.loads(call("/api/statements", wav, "audio/wav")[1])["id"]
    for n, photo in enumerate(photos, 1):
        assert call(f"/api/statements/{new}/photos/{n}", photo, "image/png")[0] == 200
    body = {"text": text, "speaker": "A <b>", "reviewer": "R", "checked": True, "consent": True, "photos": len(photos)}
    assert call(f"/api/statements/{new}/seal", body)[0] == 200
    return new


def sections(html):
    """The statements shown, and the photos shown."""
    html = html.decode()
    assert "<b>" not in html, "text from a statement became markup"
    found = lambda part: re.findall(r'href="/report/([0-9a-f-]+)"', part)
    before, _, photos = html.partition("<h3>Photos</h3>")
    return found(before), found(photos)


def find(q, **more):
    status, html = call("/search?" + urllib.parse.urlencode({"q": q, **more}))
    assert status == 200, status
    return sections(html)


def ready():
    for _ in range(240):
        if b"still being added" not in call("/search")[1]:
            return
        time.sleep(0.5)
    raise SystemExit("FAIL: the index was not filled")


def child():
    out = subprocess.run(["pgrep", "-P", str(server.pid), "-f", "index"], capture_output=True, text=True)
    return [int(p) for p in out.stdout.split()]


def ok(what):
    print("ok:", what, flush=True)


server, url = start()
try:
    ladder = seal("I was going up when I fell from the ladder. My arm hurts.")
    gas = seal("The gas detector GD-207 failed its weekly check.", [picture(circle, RED)])
    oil = seal("Oil leaked from the pump. " + "We waited for the supervisor. " * 30 + "Then the fire alarm rang.",
               [picture(square, BLUE), picture(triangle, GREEN)])
    hindi = seal("वह सीढ़ी से गिर गया।")
    ready()

    assert find("man dropped off some steps")[0][0] == ladder
    assert find("GD-207")[0][0] == find("gd207")[0][0] == gas
    assert find("GD-208")[0] == find("birthday cake recipe")[0] == []
    assert find("सीढ़ी")[0] == [hindi]
    assert oil in find("a siren went off")[0][:2], "the end of a long statement was not found"
    assert find("ladder", since=(date.today() + timedelta(2)).isoformat()) == ([], [])
    ok("statements by meaning, tag, other script and date")

    assert find("a red circle")[1][0] == gas
    assert find("a blue square")[1][0] == oil
    assert sections(call(f"/search?like={gas}/1")[1])[1][0] == gas
    form = b'--x\r\nContent-Disposition: form-data; name="photo"; filename="p.png"\r\n\r\n%s\r\n--x--\r\n'
    kind = "multipart/form-data; boundary=x"
    green = form % picture(triangle, GREEN, 260)
    status, html = call("/search/photo", green, kind, {"Sec-Fetch-Site": "same-origin"})
    assert status == 200 and sections(html)[1][0] == oil and f"/photo/{oil}/2".encode() in html
    assert call("/search/photo", green, kind, {"Sec-Fetch-Site": "cross-site"})[0] == 403
    assert b"can&#39;t be read" in call("/search/photo", form % b"text", kind)[1].replace(b"'", b"&#39;")
    ok("photos by words and by another photo")

    ask = {"model": "search", "messages": [{"role": "user", "content": "GD-207"}]}
    reply = json.loads(call("/v1/chat/completions", ask)[1])["choices"][0]["message"]["content"]
    assert reply.startswith(f"[{gas}]") and "failed its weekly check" in reply
    ok("OpenAI-compatible endpoint")

    for pid in child():
        os.kill(pid, signal.SIGKILL)
    assert find("GD-207")[0][0] == gas
    assert json.loads(call("/healthz")[1])["search_failures"] == 1
    ok("survives a killed search process")

    server.terminate(); server.wait()
    for folder, _, names in os.walk(os.path.join(INDEX, "texts")):
        for name in names:
            with open(os.path.join(folder, name), "wb") as f:
                f.write(b"damaged")
    server, url = start()
    find("GD-207")  # notices the damage
    ready()
    assert find("GD-207")[0][0] == gas and find("a red circle")[1][0] == gas
    ok("makes a damaged index again")

    # The tests can't wait until a statement is old enough to be deleted, so cut the
    # ledger off after the first one
    server.terminate(); server.wait()
    ledger = os.path.join(DATA, "ledger.jsonl")
    first = open(ledger).readline()
    assert ladder in first
    with open(ledger, "w") as f:
        f.write(first)
    server, url = start()
    ready()
    assert find("GD-207")[0][:1] != [gas] and gas not in find("a red circle")[1]
    assert find("man dropped off some steps")[0][0] == ladder
    for name in ("texts.done", "photos.done"):
        assert gas not in open(os.path.join(INDEX, name)).read()
    ok("forgets a deleted statement")
finally:
    server.kill()
    shutil.rmtree(WORK, ignore_errors=True)
