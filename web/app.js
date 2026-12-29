const $ = (i) => document.getElementById(i),
  H = { "X-Statement": "1", "Content-Type": "application/json" };
let wav, url, id, recorder, timer, checking;
const fail = (m) => {
  // An open photo covers the page
  const e = $($("editor").open ? "err2" : "err");
  e.textContent = m;
  e.hidden = !m;
  if (m) e.scrollIntoView({ block: "nearest" });
};
async function api(path, opt) {
  let r;
  try {
    r = await fetch(path, opt);
  } catch (e) {
    throw Error("The server did not answer. Check the network and try again.");
  }
  const j = await r.json();
  if (!r.ok) throw Error(j.error);
  return j;
}
function el(t, c, s) {
  const e = document.createElement(t);
  if (c) e.className = c;
  if (s !== undefined) e.textContent = s;
  return e;
}
const canRecord = !!(navigator.mediaDevices && window.MediaRecorder);
$("nomic").hidden = canRecord;
function consented(from) {
  const yes = $(from).checked;
  $("consent").checked = $("consent2").checked = yes;
  $("rec").disabled = $("nrec").disabled = !yes || !canRecord;
  $("pick").disabled = !yes;
}
for (const i of ["consent", "consent2"]) $(i).onchange = () => consented(i);
async function toWav(blob) {
  const ctx = new AudioContext();
  let b;
  try {
    b = await ctx.decodeAudioData(await blob.arrayBuffer());
  } catch (e) {
    throw Error("This file can't be read as audio.");
  } finally {
    ctx.close();
  }
  if (b.duration > 301)
    throw Error("The recording is longer than 5 minutes. Record it in parts.");
  const o = new OfflineAudioContext(
      1,
      Math.max(1, Math.ceil(b.duration * 16000)),
      16000,
    ),
    s = o.createBufferSource();
  s.buffer = b;
  s.connect(o.destination);
  s.start();
  const x = (await o.startRendering()).getChannelData(0),
    v = new DataView(new ArrayBuffer(44 + x.length * 2));
  const str = (p, t) => {
    for (let i = 0; i < t.length; i++) v.setUint8(p + i, t.charCodeAt(i));
  };
  str(0, "RIFF");
  v.setUint32(4, 36 + x.length * 2, true);
  str(8, "WAVEfmt ");
  v.setUint32(16, 16, true);
  v.setUint16(20, 1, true);
  v.setUint16(22, 1, true);
  v.setUint32(24, 16000, true);
  v.setUint32(28, 32000, true);
  v.setUint16(32, 2, true);
  v.setUint16(34, 16, true);
  str(36, "data");
  v.setUint32(40, x.length * 2, true);
  for (let i = 0; i < x.length; i++)
    v.setInt16(44 + i * 2, Math.max(-1, Math.min(1, x[i])) * 32767, true);
  return new Blob([v], { type: "audio/wav" });
}
async function use(blob) {
  fail("");
  try {
    wav = await toWav(blob);
    if (url) URL.revokeObjectURL(url);
    url = URL.createObjectURL(wav);
    $("play1").src = $("play2").src = url;
    $("ready").hidden = false;
  } catch (e) {
    fail(e.message);
  }
}
// Record until the button is pressed again, or for `limit` seconds
async function record(button, time, limit, done) {
  if (recorder) {
    recorder.stop();
    return;
  }
  fail("");
  let stream;
  try {
    stream = await navigator.mediaDevices.getUserMedia({ audio: true });
  } catch (e) {
    fail(
      "The browser blocked the microphone. Allow it in the address bar, then try again.",
    );
    return;
  }
  const parts = [],
    name = button.textContent,
    t0 = Date.now();
  recorder = new MediaRecorder(stream);
  recorder.ondataavailable = (e) => parts.push(e.data);
  recorder.onstop = () => {
    clearInterval(timer);
    stream.getTracks().forEach((t) => t.stop());
    button.textContent = name;
    time.hidden = true;
    const type = recorder.mimeType;
    recorder = null;
    done(new Blob(parts, { type }));
  };
  recorder.start();
  button.textContent = "Stop recording";
  time.textContent = "0:00";
  time.hidden = false;
  timer = setInterval(() => {
    const s = Math.floor((Date.now() - t0) / 1000);
    time.textContent =
      Math.floor(s / 60) + ":" + String(s % 60).padStart(2, "0");
    if (s >= limit && recorder) recorder.stop();
  }, 250);
}
$("rec").onclick = async () => {
  await record($("rec"), $("time"), 300, (blob) => {
    $("pick").disabled = false;
    use(blob);
  });
  if (recorder && recorder.state === "recording") {
    $("ready").hidden = true;
    $("pick").disabled = true;
  }
};
const transcribe = (body) =>
  api("api/statements?choice=" + encodeURIComponent($("model").value), {
    method: "POST",
    headers: { "X-Statement": "1", "Content-Type": "audio/wav" },
    body,
  });
$("pick").onclick = () => $("file").click();
$("file").onchange = () => {
  if ($("file").files[0]) use($("file").files[0]);
  $("file").value = "";
};
$("again").onclick = () => {
  $("ready").hidden = true;
  wav = null;
};
$("send").onclick = async () => {
  fail("");
  $("ready").hidden = true;
  $("wait").hidden = false;
  $("rec").disabled = $("pick").disabled = true;
  try {
    const r = await transcribe(wav);
    id = r.id;
    $("text").value = r.text;
    $("notices").replaceChildren(...r.notices.map((n) => el("p", "note", n)));
    $("s1").hidden = true;
    $("s2").hidden = $("s3").hidden = false;
    $("s2").scrollIntoView();
    check();
  } catch (e) {
    fail(e.message);
    $("ready").hidden = false;
    consented("consent");
  } finally {
    $("wait").hidden = true;
  }
};
// Photos stay on the tablet until sealing, as the camera made them. Each has `marks`:
// a rectangle, and what was said about it
const photos = [];
let sealing = false;
const numbered = () => {
  let n = 0;
  for (const p of photos) for (const m of p.marks) m.n = ++n;
};
function showPhotos() {
  numbered();
  $("photos").replaceChildren(
    ...photos.map((p, i) => {
      const f = el("figure"),
        c = el("canvas"),
        a = el("button", "", "Mark and describe"),
        b = el("button", "plain", "Remove");
      c.width = p.small.width;
      c.height = p.small.height;
      c.getContext("2d").drawImage(p.small, 0, 0);
      p.marks.forEach((m) => frame(c, m.box, m.n));
      c.setAttribute("role", "img");
      c.setAttribute("aria-label", "Photo " + (i + 1));
      b.setAttribute("aria-label", "Remove photo " + (i + 1));
      a.disabled = b.disabled = sealing;
      a.onclick = () => edit(p);
      b.onclick = () => {
        if (p.marks.length && !confirm("Remove this photo and its notes?"))
          return;
        photos.splice(i, 1);
        changed();
        showPhotos();
      };
      f.append(c, a, b);
      p.marks.forEach((m) => f.append(el("p", "q", m.n + ". " + m.text)));
      return f;
    }),
  );
  $("photos").hidden = !photos.length;
  $("snap").disabled = $("choose").disabled = sealing || photos.length >= 10;
}
// A rectangle on a canvas, wide enough to see on any picture
function frame(c, b, n) {
  const g = c.getContext("2d"),
    u = Math.max(c.width, c.height) / 300,
    r = [b.x * c.width, b.y * c.height, b.width * c.width, b.height * c.height];
  g.lineWidth = u * 3;
  g.strokeStyle = "#fff";
  g.strokeRect(...r);
  g.lineWidth = u * 1.5;
  g.strokeStyle = "#c4161c";
  g.strokeRect(...r);
  if (!n) return;
  g.font = "bold " + u * 14 + "px sans-serif";
  const w = g.measureText(n).width + u * 8;
  g.fillStyle = "#c4161c";
  g.fillRect(r[0], r[1], w, u * 18);
  g.fillStyle = "#fff";
  g.fillText(n, r[0] + u * 4, r[1] + u * 14);
}
let photo, picture, mark, start;
async function edit(p) {
  photo = p;
  mark = null;
  picture = await createImageBitmap(p.blob);
  const k = Math.min(1, 1600 / Math.max(picture.width, picture.height));
  $("board").width = Math.max(1, picture.width * k);
  $("board").height = Math.max(1, picture.height * k);
  $("editor").showModal();
  fail("");
  draw();
}
function draw(box) {
  if (!photo) return;
  const c = $("board");
  numbered();
  c.getContext("2d").drawImage(picture, 0, 0, c.width, c.height);
  photo.marks.forEach((m) => frame(c, m.box, m.n));
  if (box) frame(c, box);
  $("chips").replaceChildren(
    ...photo.marks.map((m) => {
      const b = el("button", m === mark ? "" : "plain", "Note " + m.n);
      b.disabled = !!recorder || busyNote;
      b.onclick = () => choose(m);
      return b;
    }),
  );
}
let busyNote = false;
function choose(m) {
  if (!photo) return;
  mark = m;
  $("notebox").hidden = !m;
  $("nready").hidden = !m || !m.id;
  $("nrec").textContent = m && m.id ? "Record again" : "Record note";
  if (m && m.id) {
    $("nplay").src = m.url;
    $("ntext").value = m.text;
    checkNote();
  }
  draw();
}
// Rectangles without words are not kept
function tidy() {
  photo.marks = photo.marks.filter((m) => m.id && m.text.trim());
}
function add(box) {
  tidy();
  const total = photos.reduce((n, p) => n + p.marks.length, 0);
  if (total >= 20) {
    fail("A statement can have 20 photo notes.");
    draw();
    return;
  }
  const m = { box, text: "" };
  photo.marks.push(m);
  choose(m);
  $("notebox").scrollIntoView({ block: "nearest" });
}
const at = (e) => {
    const r = $("board").getBoundingClientRect(),
      part = (v) => Math.min(1, Math.max(0, v));
    return [
      part((e.clientX - r.left) / r.width),
      part((e.clientY - r.top) / r.height),
    ];
  },
  between = ([a, b], [c, d]) => ({
    x: Math.min(a, c),
    y: Math.min(b, d),
    width: Math.abs(a - c),
    height: Math.abs(b - d),
  });
$("board").onpointerdown = (e) => {
  if (recorder || busyNote || !e.isPrimary) return;
  start = at(e);
  $("board").setPointerCapture(e.pointerId);
};
$("board").onpointermove = (e) => {
  if (start) draw(between(start, at(e)));
};
$("board").onpointerup = (e) => {
  if (!start) return;
  const box = between(start, at(e));
  start = null;
  // A tap is not a rectangle
  if (box.width > 0.02 && box.height > 0.02) add(box);
  else draw();
};
$("board").onpointercancel = () => {
  start = null;
  draw();
};
$("whole").onclick = () => add({ x: 0, y: 0, width: 1, height: 1 });
$("nremove").onclick = () => {
  photo.marks = photo.marks.filter((m) => m !== mark);
  changed();
  choose(null);
};
// While a note is recorded or transcribed, nothing else can be done with the photo
function lock(on) {
  busyNote = on;
  for (const i of ["whole", "close", "nremove"]) $(i).disabled = on;
  draw();
}
$("nrec").onclick = async () => {
  const m = mark;
  await record($("nrec"), $("ntime"), 60, async (blob) => {
    $("nrec").disabled = true;
    $("nwait").hidden = false;
    try {
      const sound = await toWav(blob),
        r = await transcribe(sound);
      if (m.url) URL.revokeObjectURL(m.url);
      Object.assign(m, { id: r.id, text: r.text, notices: r.notices });
      m.url = URL.createObjectURL(sound);
      changed();
      if (r.notices.length) fail(r.notices.join(" "));
    } catch (e) {
      fail(e.message);
    } finally {
      $("nwait").hidden = true;
      consented("consent");
      lock(false);
      choose(m);
    }
  });
  if (recorder && recorder.state === "recording") lock(true);
};
$("ntext").oninput = () => {
  mark.text = $("ntext").value;
  changed();
  clearTimeout(checking);
  checking = setTimeout(checkNote, 400);
};
async function checkNote() {
  const m = mark;
  if (m && m.id) await highlight(m.text, m.id, $("nmarked"), $("nplay"));
}
$("close").onclick = () => $("editor").close();
$("editor").oncancel = (e) => {
  if (recorder || busyNote) e.preventDefault();
};
$("editor").onclose = () => {
  $("nplay").pause();
  tidy();
  picture.close();
  photo = mark = null;
  $("notebox").hidden = true;
  showPhotos();
};
// Whoever changes something must compare it again
function changed() {
  $("checked").checked = false;
  ok();
}
async function addPhotos(input) {
  const files = [...input.files];
  fail("");
  for (const f of files) {
    if (photos.length >= 10) {
      fail("A statement can have 10 photos. The others were not added.");
      break;
    }
    if (f.size > 25e6) {
      fail("A photo is larger than 25 MB. Use a smaller one.");
      continue;
    }
    try {
      // Read it now: a phone may take the file away later
      const blob = new Blob([await f.arrayBuffer()], { type: f.type });
      if (!/^image\/(jpeg|png)$/.test(f.type)) throw Error();
      const image = await createImageBitmap(blob),
        small = el("canvas"),
        k = Math.min(1, 320 / Math.max(image.width, image.height));
      small.width = Math.max(1, image.width * k);
      small.height = Math.max(1, image.height * k);
      small.getContext("2d").drawImage(image, 0, 0, small.width, small.height);
      image.close();
      photos.push({ blob, small, marks: [] });
    } catch (e) {
      fail("A photo can't be read. Use a JPEG or PNG file.");
    }
  }
  input.value = "";
  showPhotos();
}
$("snap").onclick = () => $("camera").click();
$("choose").onclick = () => $("album").click();
for (const i of ["camera", "album"]) $(i).onchange = () => addPhotos($(i));
let until = 0;
function hear(a, t) {
  a.currentTime = Math.max(0, t[0] / 1000 - 0.7);
  until = t[1] / 1000 + 0.7;
  a.play();
}
for (const i of ["play2", "nplay"])
  $(i).ontimeupdate = () => {
    if (until && $(i).currentTime >= until) {
      until = 0;
      $(i).pause();
    }
  };
// Show the text with the words to check. Tapping one plays it. Returns the answer of
// the server, or nothing if the text has changed since
async function highlight(text, id, m, player) {
  const now = (m.asked = {});
  let r;
  try {
    r = await api("api/check", {
      method: "POST",
      headers: H,
      body: JSON.stringify({ text, id }),
    });
  } catch (e) {
    fail(e.message);
    return;
  }
  if (now !== m.asked) return;
  // The server counts characters, JavaScript counts UTF-16 units
  const c = Array.from(text);
  m.replaceChildren();
  let p = 0;
  for (const [a, b, k, t] of r.flags) {
    const w = el("mark", k, c.slice(a, b).join(""));
    p < a && m.append(c.slice(p, a).join(""));
    m.append(w);
    p = b;
    if (t) {
      w.tabIndex = 0;
      w.setAttribute("role", "button");
      w.onclick = () => hear(player, t);
      w.onkeydown = (e) => {
        if (e.key === "Enter" || e.key === " ") {
          e.preventDefault();
          hear(player, t);
        }
      };
    }
  }
  m.append(c.slice(p).join(""));
  return r;
}
async function check() {
  const r = await highlight($("text").value, id, $("marked"), $("play2"));
  if (!r) return;
  $("tap").hidden = !r.flags.some((f) => f[3]);
  $("draft").replaceChildren();
  for (const { name: k, sentences: v } of r.draft) {
    $("draft").append(el("h3", "", k));
    if (v.length) v.forEach((s) => $("draft").append(el("p", "q", s)));
    else $("draft").append(el("p", "none", "Nothing suggested"));
  }
}
$("text").oninput = () => {
  $("checked").checked = false;
  ok();
  clearTimeout(checking);
  checking = setTimeout(check, 400);
};
const ok = () =>
  ($("seal").disabled = !(
    !sealing &&
    $("checked").checked &&
    $("text").value.trim() &&
    $("speaker").value.trim() &&
    $("reviewer").value.trim()
  ));
for (const i of ["speaker", "reviewer", "checked"]) $(i).oninput = ok;
$("seal").onclick = async () => {
  fail("");
  const body = JSON.stringify({
    text: $("text").value,
    speaker: $("speaker").value,
    reviewer: $("reviewer").value,
    checked: $("checked").checked,
    consent: $("consent").checked,
    photos: photos.length,
    notes: photos.flatMap((p, i) =>
      p.marks.map((m) => ({
        draft: m.id,
        photo: i + 1,
        ...m.box,
        text: m.text,
      })),
    ),
  });
  busy(true);
  try {
    for (const [i, p] of photos.entries())
      await api("api/statements/" + id + "/photos/" + (i + 1), {
        method: "POST",
        headers: { "X-Statement": "1", "Content-Type": p.blob.type },
        body: p.blob,
      });
    const r = await api("api/statements/" + id + "/seal", {
      method: "POST",
      headers: H,
      body,
    });
    $("s0").hidden = true;
    $("s2").hidden = $("s3").hidden = true;
    $("s4").hidden = false;
    $("done").textContent = "Saved as " + r.id;
    $("hash").textContent = "Seal: " + r.hash;
    $("open").href = "report/" + r.id;
    $("s4").scrollIntoView();
    list();
  } catch (e) {
    fail(e.message);
  } finally {
    busy(false);
  }
};
function busy(on) {
  sealing = on;
  $("seal").textContent = on ? "Sealing" : "Seal statement";
  for (const i of ["text", "speaker", "reviewer", "checked", "drop"])
    $(i).disabled = on;
  showPhotos();
  ok();
}
$("next").onclick = () => location.reload();
$("drop").onclick = () => {
  if (confirm("Discard the photos, the recordings and the text?")) location.reload();
};
async function setup() {
  try {
    const r = await api("api/setup");
    $("demo").hidden = !r.choices.some((c) => c.model === "demo");
    $("model").replaceChildren(
      ...r.choices.map((c) => {
        const o = el("option", "", c.label);
        o.value = c.model;
        return o;
      }),
    );
    let last;
    try {
      last = localStorage.getItem("model");
    } catch (e) {}
    $("model").value =
      [last, r.chosen].find((v) =>
        [...$("model").options].some((o) => o.value === v),
      ) || $("model").options[0].value;
    $("spoken").hidden = r.choices.length < 2;
  } catch (e) {
    fail(e.message);
  }
}
$("model").onchange = () => {
  try {
    localStorage.setItem("model", $("model").value);
  } catch (e) {}
};
async function list() {
  try {
    const r = await api("api/statements"),
      s = $("state");
    s.className = r.problems.length
      ? "bad"
      : r.statements.length
        ? "good"
        : "soft";
    s.textContent = r.problems.length
      ? "Evidence check failed. " + r.problems.join(" ")
      : r.statements.length
        ? "Evidence check passed."
        : "Sealed statements will appear here.";
    $("checked_at").textContent =
      r.checked_at && r.statements.length
        ? "Every file was last checked " +
          new Date(r.checked_at).toLocaleString() +
          "."
        : "";
    $("list").replaceChildren(
      ...r.statements.map((x) => {
        const li = el("li"),
          a = el("a", "", x.speaker);
        a.href = "report/" + x.id;
        a.target = "_blank";
        a.rel = "noopener";
        li.append(
          a,
          el(
            "div",
            "soft",
            new Date(x.sealed_at).toLocaleString() +
              ", " +
              Math.round(x.seconds) +
              " s, " +
              (x.photos
                ? x.photos + (x.photos > 1 ? " photos, " : " photo, ")
                : "") +
              x.id,
          ),
        );
        return li;
      }),
    );
  } catch (e) {
    fail(e.message);
  }
}
setup();
list();
