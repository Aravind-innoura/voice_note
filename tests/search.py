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


def sound():
    data = struct.pack("<48000h", *(((i * 37) % 200 - 100) * 60 for i in range(48000)))
    wav = b"RIFF\0\0\0\0WAVEfmt " + struct.pack("<IHHIIHH", 16, 1, 1, 16000, 32000, 2, 16)
    wav += b"data" + struct.pack("<I", len(data)) + data
    return wav


def draft():
    new = json.loads(call("/api/drafts", {"writer": "w"})[1])["id"]
    speak(new, 0, sound())
    return new


def speak(new, n, wav):
    path = f"/api/drafts/{new}/recordings/{n}"
    assert call(path, wav, "audio/wav")[0] == 200
    assert call(path + "/text", b"")[0] == 200


def seal(text, photos=(), new=None, notes=()):
    """Notes are (photo, text)."""
    new = new or draft()
    for n, photo in enumerate(photos, 1):
        assert call(f"/api/drafts/{new}/photos/{n}", photo, "image/png")[0] == 200
    for n in range(len(notes)):
        speak(new, n + 1, sound())
    work = {"text": text, "speaker": "A <b>", "consent": True, "photos": list(range(1, len(photos) + 1)),
            "notes": [{"recording": n, "photo": p, "text": t, "x": 0.1, "y": 0.2, "width": 0.5, "height": 0.5}
                      for n, (p, t) in enumerate(notes, 1)]}
    body = {"writer": "w", "work": work, "reviewer": "R", "checked": True}
    assert call(f"/api/drafts/{new}/seal", body)[0] == 200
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
    ready()

    assert find("man dropped off some steps")[0][0] == ladder
    assert find("GD-207")[0][0] == find("gd207")[0][0] == gas
    assert find("GD-208")[0] == find("birthday cake recipe")[0] == []
    assert find("سقط") == ([], [])
    assert oil in find("a siren went off")[0][:2], "the end of a long statement was not found"
    assert find("ladder", since=(date.today() + timedelta(2)).isoformat()) == ([], [])
    ok("statements by meaning, tag and date")

    # A note on a photo: found by its words, with the photo, its rectangle and its voice
    bolts = seal("We stopped the job.", [picture(circle, BLUE)], notes=[(1, "Two bolts are missing on this flange.")])
    ready()
    assert find("loose or absent screws")[0][0] == bolts
    html = call("/search?q=missing+bolts")[1].decode()
    assert f"/note/{bolts}/1" in html and 'x="10.00%"' in html and f"/photo/{bolts}/1" in html
    ok("notes on photos")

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

    # Seal one as if it were recorded 61 days ago, and delete it by its age
    old = "%s-0123abcd" % (date.today() - timedelta(61)).strftime("%Y%m%d")
    new = draft()
    os.rename(os.path.join(DATA, new), os.path.join(DATA, old))
    seal("The gauge PT-900 was broken.", [picture(square, GREEN)], old)
    ready()
    assert find("PT-900")[0] == [old] and old in find("a green square")[1]
    running = subprocess.run([PROGRAM, "purge", "--days", "60", "--data", DATA], capture_output=True, text=True)
    assert running.returncode != 0 and "Stop it first" in running.stderr
    server.terminate(); server.wait()
    subprocess.run([PROGRAM, "purge", "--days", "60", "--data", DATA], check=True, stdout=subprocess.DEVNULL)
    server, url = start()
    ready()
    assert find("PT-900")[0] == [] and old not in find("a green square")[1]
    assert find("man dropped off some steps")[0][0] == ladder
    for name in ("texts.done", "photos.done"):
        assert old not in open(os.path.join(INDEX, name)).read()
    ok("forgets a deleted statement")
finally:
    server.kill()
    shutil.rmtree(WORK, ignore_errors=True)
