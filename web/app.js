const $ = (i) => document.getElementById(i),
  H = { "X-Statement": "1", "Content-Type": "application/json" };
const LIMIT = 300; // the longest recording the server accepts, in seconds

let wav, url, id, recorder, timer, checking;
// Set once the statement is sealed, so leaving afterwards is not a loss.
let sealed = false;
// Set just before a reload we asked for, to tell it apart from a mis-tap.
let leaving = false;
// Clear pressed while recording: the audio being captured must be thrown away.
let discarding = false;
// Which way of adding a photo is open, if any: "cam", "picking" or null.
let path = null;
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
  $("needconsent").hidden = yes;
  keepSoon();
}
for (const i of ["consent", "consent2"]) $(i).onchange = () => consented(i);

/* ------------------------------------------------------------ the page state */

const clock = (seconds) =>
  Math.floor(seconds / 60) + ":" + String(seconds % 60).padStart(2, "0");

// 1 = photos, 2 = record, 3 = correct, 4 = seal, 5 = done. Earlier steps get ticked.
const STEP_NAMES = ["Photos", "Record", "Correct", "Seal"];
function setStep(n) {
  for (const i of [1, 2, 3, 4]) {
    const box = $("step" + i);
    box.classList.toggle("done", i < n);
    if (i === n) box.setAttribute("aria-current", "step");
    else box.removeAttribute("aria-current");
    // The tick replaces the number, and the number was all a screen reader had
    // to say where you are in the four steps.
    box.setAttribute(
      "aria-label",
      `Step ${i} of 4, ${STEP_NAMES[i - 1]}${i < n ? ", done" : ""}`,
    );
    $("step" + i + "n").textContent = i < n ? "\u2713" : String(i);
  }
}

// Anything that would be lost if the page were closed or reloaded now.
const inProgress = () => !sealed && !!(id || wav || recorder || photos.length);

// The Clear button only shows when there is something to clear.
const syncClear = () => ($("clear").hidden = !inProgress());

// Losing an unsealed statement costs the whole recording, and tablets reload on
// their own when the camera opens or memory runs low. Ask first. This box is
// the browser's own and cannot be restyled, so it is left for the two cases the
// browser keeps to itself: closing the tab and reloading it.
window.addEventListener("beforeunload", (event) => {
  if (leaving || !inProgress()) return;
  event.preventDefault();
  event.returnValue = "";
});

// Clicking out of the page — the Search link — asks here, in this page's own
// words. Nothing is actually lost: the draft stays on the tablet and is picked
// up again on the way back, so say that rather than threatening.
for (const link of document.querySelectorAll("a[href]:not([target])"))
  link.addEventListener("click", async (event) => {
    // A click that opens another tab or window leaves nothing behind.
    if (
      event.button ||
      event.metaKey ||
      event.ctrlKey ||
      event.shiftKey ||
      event.altKey
    )
      return;
    if (leaving || !inProgress()) return;
    event.preventDefault();
    const go = await ask(
      "It is kept as a draft on this tablet: come back and you pick up where you left off. It only leaves the tablet when you seal it.",
      { title: "Leave this statement?", ok: "Leave", cancel: "Stay", danger: true },
    );
    if (!go) return;
    leaving = true;
    location.href = link.href;
  });

function reload() {
  leaving = true;
  location.reload();
}

/* ----------------------------------------------------------------- the tabs */

// Giving a statement and reading old ones are different jobs, so they are
// separate tabs. Switching never reloads, so a recording in progress is safe.
function showTab(which) {
  const reading = which === "sealed";
  $("pane-new").hidden = reading;
  $("pane-sealed").hidden = !reading;
  $("progress").hidden = reading;
  for (const [side, on] of [
    ["tabnew", !reading],
    ["tabsealed", reading],
  ])
    if (on) $(side).setAttribute("aria-current", "page");
    else $(side).removeAttribute("aria-current");
  if (reading) {
    list();
    window.scrollTo(0, 0);
  }
}

$("tabnew").onclick = () => showTab("new");
$("tabsealed").onclick = () => showTab("sealed");
$("allsealed").onclick = () => showTab("sealed");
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
    showRecord();
    $("ready").scrollIntoView({ block: "nearest" });
    keep();
    syncClear();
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
    // Only the statement's own clock ticks on the Record section
    statement = button.id === "rec",
    t0 = Date.now();
  recorder = new MediaRecorder(stream);
  recorder.ondataavailable = (e) => parts.push(e.data);
  recorder.onstop = () => {
    clearInterval(timer);
    stream.getTracks().forEach((t) => t.stop());
    button.textContent = name;
    time.hidden = true;
    time.classList.remove("near");
    if (statement) $("s1").classList.remove("recording");
    document.title = "Incident statements";
    syncClear();
    const type = recorder.mimeType;
    recorder = null;
    if (discarding) {
      discarding = false; // cleared while recording: keep none of it
      return;
    }
    done(new Blob(parts, { type }));
  };
  recorder.start();
  button.textContent = "Stop recording";
  if (statement) $("s1").classList.add("recording");
  syncClear();
  time.textContent = "0:00 / " + clock(limit);
  time.hidden = false;
  // The clock says how much is left, and stays in the tab too: the screen may
  // dim, or the user may switch away.
  timer = setInterval(() => {
    const s = Math.floor((Date.now() - t0) / 1000),
      left = Math.max(0, limit - s);
    time.textContent = clock(s) + " / " + clock(limit);
    time.classList.toggle("near", left <= 30);
    document.title =
      (recorder ? "\u25cf " + clock(s) + " \u00b7 " : "") +
      "Incident statements";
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
  keep();
  syncClear();
};
$("send").onclick = async () => {
  fail("");
  $("ready").hidden = true;
  $("wait").hidden = false;
  $("rec").disabled = $("pick").disabled = true;
  try {
    const r = await transcribe(wav);
    id = r.id;
    syncClear();
    $("text").value = r.text;
    $("notices").replaceChildren(...r.notices.map((n) => el("p", "note", n)));
    $("s1").hidden = true;
    $("s2").hidden = false;
    $("s3").hidden = true; // the seal waits for the Next button
    setStep(3);
    keepSoon();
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
// The summary of what is about to be sealed: the words, the photos with their
// notes, and the recording. Built when the seal step is opened, so it is what
// stands there at that moment and not what stood there before the corrections.
function showSummary() {
  const target = $("summary");
  target.replaceChildren();
  const block = (title, ...rest) => {
    const d = el("div", "sum-block");
    d.append(el("h3", "", title), ...rest);
    return d;
  };

  const statement = el("p", "text", $("text").value.trim() || "(no text yet)");
  statement.dir = "auto";
  target.append(block("Statement", statement));

  const list = el("ul", "sum-list");
  photos.forEach((p, i) => {
    const li = el("li");
    li.append(el("b", "", "Photo " + (i + 1)));
    // The picture itself, with its rectangles on it: a list of the notes does
    // not say what is being signed.
    const thumb = el("canvas", "sum-thumb");
    thumb.width = p.small.width;
    thumb.height = p.small.height;
    thumb.getContext("2d").drawImage(p.small, 0, 0);
    p.marks.forEach((m) => frame(thumb, m.box, m.n));
    thumb.setAttribute("role", "img");
    thumb.setAttribute("aria-label", "Photo " + (i + 1));
    li.append(thumb);
    if (p.marks.length)
      for (const m of p.marks) li.append(el("p", "q", m.n + ". " + m.text));
    else li.append(el("span", "soft", " no notes"));
    list.append(li);
  });
  const notes = photos.reduce((n, p) => n + p.marks.length, 0);
  target.append(
    block(
      `Photos (${photos.length}) and their notes (${notes})`,
      list,
      notes ? "" : el("p", "soft", "No photo has a note yet."),
    ),
  );

  const audio = el("audio");
  audio.controls = true;
  audio.setAttribute("aria-label", "The recording that will be sealed");
  if (url) audio.src = url;
  const length = el("span", "soft", "");
  audio.onloadedmetadata = () => {
    if (isFinite(audio.duration))
      length.textContent = " " + clock(Math.round(audio.duration));
  };
  target.append(block("Recording", audio, length));
}

// Next: the seal is the step after this one, and it comes on its own: the
// photos and the text are in its summary, not stacked above it.
$("toSeal").onclick = () => {
  showSummary();
  $("s0").hidden = true;
  $("s2").hidden = true;
  $("s3").hidden = false;
  setStep(4);
  window.scrollTo(0, 0);
  $("speaker").focus({ preventScroll: true });
};

// Back to the words, to change something in the summary before signing it.
$("backText").onclick = () => {
  $("s3").hidden = true;
  $("s0").hidden = false;
  $("s2").hidden = false;
  setStep(3);
  $("s2").scrollIntoView({ block: "nearest" });
};
// Photos stay on the tablet until sealing, as the camera made them. Each has `marks`:
// a rectangle, and what was said about it
const photos = [];
let sealing = false;
const numbered = () => {
  let n = 0;
  for (const p of photos) for (const m of p.marks) m.n = ++n;
};
// The photo comes first: until there is one, the record step is not offered.
// A recording that already exists counts too, so that a reload never hides
// work that was already done.
function showRecord() {
  if (id || sealed) return;
  const ready = photos.length > 0 || !!wav || !!recorder;
  $("s1").hidden = !ready;
  syncAdd();
  setStep(ready ? 2 : 1);
}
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
      b.onclick = async () => {
        const notes = p.marks.length;
        if (
          notes &&
          !(await ask(
            `Its ${notes === 1 ? "note" : `${notes} notes`} go with it, and a sealed statement can't be changed.`,
            { title: "Remove this photo?", ok: "Remove", danger: true },
          ))
        )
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
  $("addphoto").disabled = sealing || photos.length >= 10;
  showRecord();
  syncAdd();
  $("needphoto").hidden = photos.length > 0;
  ok();
  syncClear();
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
  keepPhotosSoon();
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
      m.sound = sound;
      changed();
      keepPhotos();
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
  keepPhotosSoon();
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
  keepPhotos();
};
// Whoever changes something must compare it again
function changed() {
  $("checked").checked = false;
  ok();
}
// A photo as a small preview, for the strip above the record button.
async function thumbnail(blob) {
  const image = await createImageBitmap(blob),
    small = el("canvas"),
    k = Math.min(1, 320 / Math.max(image.width, image.height));
  small.width = Math.max(1, image.width * k);
  small.height = Math.max(1, image.height * k);
  small.getContext("2d").drawImage(image, 0, 0, small.width, small.height);
  image.close();
  return small;
}

// One photo, whatever it came from: a file on the tablet, or the camera just now.
async function addPhotoBlob(blob) {
  if (photos.length >= 10) {
    fail("A statement can have 10 photos. The others were not added.");
    return;
  }
  if (blob.size > 25e6) {
    fail("A photo is larger than 25 MB. Use a smaller one.");
    return;
  }
  if (!/^image\/(jpeg|png)$/.test(blob.type)) {
    fail("A photo can't be read. Use a JPEG or PNG file.");
    return;
  }
  try {
    photos.push({ blob, small: await thumbnail(blob), marks: [] });
  } catch (e) {
    fail("A photo can't be read. Use a JPEG or PNG file.");
    return;
  }
  showPhotos();
  await keepPhotos();
}

async function addPhotos(input) {
  const files = [...input.files];
  fail("");
  for (const f of files) {
    if (photos.length >= 10) {
      fail("A statement can have 10 photos. The others were not added.");
      break;
    }
    try {
      // Read it now: a phone may take the file away later
      await addPhotoBlob(new Blob([await f.arrayBuffer()], { type: f.type }));
    } catch (e) {
      fail("A photo can't be read. Use a JPEG or PNG file.");
    }
  }
  input.value = "";
}
/* -------------------------------------------------------------- the camera */

let camstream;

// "Take a photo" opens the camera in the page. A capture input only reaches the
// camera app on a phone; on a laptop the browser ignores it and opens a file
// dialog. This uses the camera itself, on both, without leaving the page.
async function openCamera() {
  fail("");
  // Stop a stream that is already running, without closing the camera section:
  // this is called to start one, and the panel is already on screen.
  if (camstream) camstream.getTracks().forEach((t) => t.stop());
  camstream = await navigator.mediaDevices.getUserMedia({
    video: {
      facingMode: { ideal: "environment" },
      width: { ideal: 1920 },
      height: { ideal: 1080 },
    },
    audio: false,
  });
  $("camview").srcObject = camstream;
  $("cam").hidden = false;
  try {
    await $("camview").play();
  } catch (e) {
    // Autoplay can be refused; the preview still shows the first frame.
  }
}

function closeCamera() {
  if (camstream) camstream.getTracks().forEach((t) => t.stop());
  camstream = null;
  $("camview").srcObject = null;
  if (path === "cam") showPath(null);
  $("cam").hidden = true;
}

// "Add a photo" asks which way first, then only that way is on screen: the
// camera, or the photos already on the tablet. The other button is not shown
// while one of them is open.
async function askAddPhoto() {
  const way = await question(
    "Add a photo",
    "Take a new one with the tablet, or pick one that is already on it.",
    [
      {
        key: "cam",
        label: "Take a photo",
        hint: "Use this tablet's camera",
        icon: "cam",
        focus: true,
      },
      {
        key: "album",
        label: "Choose photos",
        hint: "From the photos already on it",
        icon: "album",
        kind: "plain",
      },
      { key: null, label: "Cancel", kind: "link" },
    ],
    { stack: true },
  );
  if (way === "cam") await startCamera();
  else if (way === "album") startAlbum();
}

$("addphoto").onclick = askAddPhoto;
// While there is no photo the empty card is that same button, whole: tapped
// anywhere, or reached with the keyboard.
$("photohint").onclick = () => {
  if (!$("addphoto").disabled) askAddPhoto();
};
$("photohint").onkeydown = (event) => {
  if (event.key !== "Enter" && event.key !== " ") return;
  event.preventDefault();
  $("photohint").click();
};

// Which of the two ways in is on screen: the empty card while there is no
// photo, the button once there is one, and neither while a way is open. What
// is on screen then is the camera or the file picker, and nothing else.
function syncAdd() {
  $("photohint").hidden = !!path || photos.length > 0;
  $("addrow").hidden = !!path || photos.length === 0;
}

function showPath(which) {
  path = which;
  $("cam").hidden = which !== "cam";
  $("picking").hidden = which !== "picking";
  syncAdd();
}

async function startCamera() {
  showPath("cam");
  // No camera API, or it was refused: the file input still opens the camera app
  // on most tablets, so fall back to it rather than doing nothing.
  if (!navigator.mediaDevices || !navigator.mediaDevices.getUserMedia) {
    showPath(null);
    $("camera").click();
    return;
  }
  try {
    await openCamera();
  } catch (e) {
    closeCamera();
    $("camera").click();
  }
}

function startAlbum() {
  showPath("picking");
  $("album").click();
}

$("pickfiles").onclick = () => $("album").click();
$("pickoff").onclick = () => showPath(null);

$("camoff").onclick = closeCamera;

$("shoot").onclick = async () => {
  const view = $("camview");
  if (!view.videoWidth) {
    fail("The camera is not ready yet. Try again in a moment.");
    return;
  }
  const frame2 = document.createElement("canvas");
  frame2.width = view.videoWidth;
  frame2.height = view.videoHeight;
  frame2.getContext("2d").drawImage(view, 0, 0, frame2.width, frame2.height);
  const blob = await new Promise((resolve) =>
    frame2.toBlob(resolve, "image/jpeg", 0.92),
  );
  closeCamera();
  if (blob) await addPhotoBlob(blob);
};

for (const i of ["camera", "album"])
  $(i).onchange = async () => {
    const input = $(i);
    await addPhotos(input);
    showPath(null); // back to the button that asks, with the new photos on show
  };
// The picker closed without a photo (Esc, or Cancel in the system dialog).
for (const i of ["camera", "album"]) $(i).oncancel = () => showPath(null);

/* ------------------------------------------------------- keeping work safe */

// A tablet reloads the page when the camera opens, and sometimes when memory
// runs low. Losing the recording at that moment means starting over, so the
// work in progress is kept on the tablet and picked up again after a reload.
const DRAFTS = "drafts";

function db() {
  return new Promise((resolve, reject) => {
    const open = indexedDB.open("voice-note", 1);
    open.onupgradeneeded = () => open.result.createObjectStore(DRAFTS);
    open.onsuccess = () => resolve(open.result);
    open.onerror = () => reject(open.error);
  });
}

async function shelf(mode, act) {
  const d = await db();
  try {
    return await new Promise((resolve, reject) => {
      const tx = d.transaction(DRAFTS, mode),
        req = act(tx.objectStore(DRAFTS));
      tx.oncomplete = () => resolve(req ? req.result : undefined);
      tx.onerror = () => reject(tx.error);
      tx.onabort = () => reject(tx.error);
    });
  } finally {
    d.close();
  }
}

let keeping;
const keepSoon = () => {
  clearTimeout(keeping);
  keeping = setTimeout(keep, 400);
};
let keepingPhotos;
const keepPhotosSoon = () => {
  clearTimeout(keepingPhotos);
  keepingPhotos = setTimeout(keepPhotos, 600);
};

// The small part: words, names, ticks. Written on every change.
async function keep() {
  if (!("indexedDB" in window)) return;
  if (!inProgress()) return drop();
  const meta = {
    at: Date.now(),
    wav,
    id,
    text: $("text").value,
    speaker: $("speaker").value,
    reviewer: $("reviewer").value,
    checked: $("checked").checked,
    consent: $("consent").checked,
    model: $("model").value,
    photoCount: photos.length,
  };
  try {
    await shelf("readwrite", (s) => s.put(meta, "current"));
  } catch (e) {
    // Nothing useful to do: the page still works, it just can't be reloaded.
  }
}

// The big part: the photos and the notes on them. Written only when that list
// changes, so that typing does not rewrite megabytes.
async function keepPhotos() {
  if (!("indexedDB" in window)) return;
  const kept = photos.map((p) => ({
    blob: p.blob,
    marks: p.marks.map((m) => ({
      box: m.box,
      text: m.text,
      id: m.id,
      notices: m.notices,
      sound: m.sound,
    })),
  }));
  try {
    await shelf("readwrite", (s) => s.put(kept, "photos"));
  } catch (e) {
    // Too big for what the browser will give us: keep the rest anyway.
    try {
      await shelf("readwrite", (s) => s.put([], "photos"));
    } catch (e2) {}
  }
}

async function drop() {
  if (!("indexedDB" in window)) return;
  try {
    await shelf("readwrite", (s) => {
      s.delete("current");
      s.delete("photos");
    });
  } catch (e) {}
}

// Put back what was on the page before the reload.
async function restore() {
  if (!("indexedDB" in window)) return;
  let d;
  try {
    d = await shelf("readonly", (s) => s.get("current"));
  } catch (e) {
    return;
  }
  if (!d) return;
  // The server deletes recordings that were never sealed after 7 days.
  if (Date.now() - (d.at || 0) > 7 * 24 * 3600 * 1000) return drop();

  $("consent").checked = !!d.consent;
  consented("consent");
  $("speaker").value = d.speaker || "";
  $("reviewer").value = d.reviewer || "";
  $("checked").checked = !!d.checked;
  if (d.model && [...$("model").options].some((o) => o.value === d.model))
    $("model").value = d.model;

  let kept = [];
  try {
    const stored = await shelf("readonly", (s) => s.get("photos"));
    if (Array.isArray(stored)) kept = stored;
  } catch (e) {}
  for (const k of kept) {
    try {
      const marks = (k.marks || []).map((m) => ({
        box: m.box,
        text: m.text || "",
        id: m.id,
        notices: m.notices || [],
        sound: m.sound,
        url: m.sound ? URL.createObjectURL(m.sound) : "",
      }));
      photos.push({ blob: k.blob, small: await thumbnail(k.blob), marks });
    } catch (e) {
      // A photo that can't be drawn again is dropped rather than left broken.
    }
  }
  showPhotos();

  if (d.wav instanceof Blob) {
    wav = d.wav;
    url = URL.createObjectURL(wav);
    $("play1").src = $("play2").src = url;
    $("ready").hidden = false;
  }
  showRecord();

  if (d.id) {
    id = d.id;
    $("text").value = d.text || "";
    $("s1").hidden = true;
    $("s2").hidden = false;
    $("s3").hidden = true; // the seal waits for the Next button
    setStep(3);
    check();
  } else if (wav || photos.length) setStep(2);

  ok();
  if (wav || photos.length || d.id) {
    let said =
      "Picked up where you left off. What you had at " +
      new Date(d.at).toLocaleTimeString() +
      " is still here.";
    const short = (d.photoCount || 0) - photos.length;
    if (short > 0)
      said += " " + short + " photo(s) were too big to keep. Add them again.";
    $("restored").textContent = said;
    $("restored").hidden = false;
  }
}

// The last moment before a reload takes the page away.
document.addEventListener("visibilitychange", () => {
  if (document.visibilityState === "hidden") {
    keep();
    closeCamera();
  }
});
window.addEventListener("pagehide", () => keep());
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
  // The ICAM draft sorts the speaker's own words by keyword. When no keyword
  // matched at all, say that once: four "Nothing suggested" blocks read like a
  // placeholder, not like the reason.
  const target = $("draft");
  const named = r.draft.filter((g) => g.name !== "Not grouped");
  const rest = r.draft.find((g) => g.name === "Not grouped");
  target.replaceChildren();
  if (named.some((g) => g.sentences.length)) {
    for (const { name: k, sentences: v } of named) {
      target.append(el("h3", "", k));
      if (v.length) v.forEach((s) => target.append(el("p", "q", s)));
      else target.append(el("p", "none", "Nothing suggested"));
    }
  } else {
    target.append(
      el(
        "p",
        "soft",
        "None of the ICAM words were found in this statement, so nothing was sorted. The investigator decides where it belongs.",
      ),
    );
  }
  if (rest && rest.sentences.length) {
    target.append(el("h3", "", rest.name));
    rest.sentences.forEach((s) => target.append(el("p", "q", s)));
  }
}
$("text").oninput = () => {
  $("checked").checked = false;
  ok();
  keepSoon();
  clearTimeout(checking);
  checking = setTimeout(check, 400);
};
const ok = () =>
  ($("seal").disabled = !(
    !sealing &&
    photos.length > 0 &&
    $("checked").checked &&
    $("text").value.trim() &&
    $("speaker").value.trim() &&
    $("reviewer").value.trim()
  ));
// Typing a name means the user has moved on to the seal step.
for (const i of ["speaker", "reviewer", "checked"])
  $(i).oninput = () => {
    setStep(4);
    ok();
    keepSoon();
  };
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
    sealed = true;
    drop();
    syncClear();
    $("s0").hidden = true;
    $("s2").hidden = $("s3").hidden = true;
    $("s4").hidden = false;
    $("done").textContent = "Saved as " + r.id;
    $("hash").textContent = "Seal: " + r.hash;
    $("open").href = "report/" + r.id;
    setStep(5);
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
/* ------------------------------------------------------------------ asking */

// Icons for the questions that offer a way to go rather than a yes or a no.
const ICONS = {
  cam: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M3 8.5A2.5 2.5 0 0 1 5.5 6h1.1a2 2 0 0 0 1.7-.9l.5-.8A1.5 1.5 0 0 1 10.1 3h3.8a1.5 1.5 0 0 1 1.3.7l.5.8a2 2 0 0 0 1.7.9h1.1A2.5 2.5 0 0 1 21 8.5v9A2.5 2.5 0 0 1 18.5 20h-13A2.5 2.5 0 0 1 3 17.5z"/><circle cx="12" cy="13" r="3.6"/></svg>',
  album: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><rect x="3" y="4.5" width="18" height="15" rx="2.5"/><circle cx="8.5" cy="10" r="1.8"/><path d="M4 17l4.5-4.2a1.5 1.5 0 0 1 2 0L15 17"/><path d="M14 14.5l1.6-1.4a1.5 1.5 0 0 1 2 0L21 16"/></svg>',
};

// A question in the page's own words. The browser's box brings its own chrome,
// its own buttons and none of the app around it, and on a tablet it lands in
// the middle of the screen looking like a failure.
//
// `answers` are the buttons, in the order they are shown. The promise resolves
// with the key of the one that was pressed, or null for Esc, the backdrop and
// anything that closes the box behind our back. With `stack` the answers are
// one above the other: a choice, where each one carries an icon and a line of
// its own, rather than a yes and a no.
function question(title, text, answers, { stack = false } = {}) {
  const box = $("ask");
  const row = $("ask_actions");
  $("ask_title").textContent = title;
  $("ask_text").textContent = text;
  row.classList.toggle("stack", stack);
  row.replaceChildren();
  let buttons;
  const picked = new Promise((resolve) => {
    let answered = false;
    const finish = (key) => {
      if (answered) return;
      answered = true;
      for (const b of buttons) b.onclick = null;
      box.oncancel = box.onclose = null;
      if (box.open) box.close();
      resolve(key);
    };
    // Esc closes a dialog on its own: catch it and count it as "nothing".
    box.oncancel = (event) => {
      event.preventDefault();
      finish(null);
    };
    box.onclose = () => finish(null);
    buttons = answers.map((answer) => {
      const b = document.createElement("button");
      b.type = "button";
      if (stack && (answer.icon || answer.hint)) {
        b.className = "choice" + (answer.kind ? " " + answer.kind : "");
        const icon = document.createElement("span");
        icon.className = "choice-icon";
        icon.innerHTML = ICONS[answer.icon] || "";
        const words = document.createElement("span");
        words.className = "choice-text";
        const name = document.createElement("b");
        name.textContent = answer.label;
        words.append(name);
        if (answer.hint) {
          const hint = document.createElement("small");
          hint.textContent = answer.hint;
          words.append(hint);
        }
        b.append(icon, words);
      } else {
        b.textContent = answer.label;
        b.className = answer.kind || "plain";
      }
      b.onclick = () => finish(answer.key);
      return b;
    });
    row.append(...buttons);
  });
  box.showModal();
  // The answer marked `focus` takes the focus, or else the first one: the safe
  // one, unless the question says otherwise.
  const wanted = answers.findIndex((a) => a.focus);
  (buttons[wanted < 0 ? 0 : wanted] || buttons[0])?.focus();
  return picked;
}

// A yes-or-no question. Resolves true only for yes.
async function ask(
  text,
  { title = "Are you sure?", ok = "OK", cancel = "Cancel", danger = false } = {},
) {
  const answer = await question(title, text, [
    { key: "no", label: cancel, kind: "plain", focus: true },
    { key: "yes", label: ok, kind: danger ? "rec" : "" },
  ]);
  return answer === "yes";
}

/* ------------------------------------------------------------------ clearing */

// Wipe the statement being worked on: photos, their notes, the recording, the
// words and the names. What was already sealed is on the server and is not
// touched.
async function clearAll() {
  fail("");
  if ($("editor").open) $("editor").close();
  closeCamera();
  showPath(null); // a half-open picker goes too
  if (recorder) {
    discarding = true; // stop, and keep none of the audio
    recorder.stop();
  }
  clearTimeout(checking);
  if (url) URL.revokeObjectURL(url);
  url = null;
  wav = null;
  id = null;
  for (const p of photos)
    for (const m of p.marks) if (m.url) URL.revokeObjectURL(m.url);
  photos.length = 0;
  for (const i of ["text", "speaker", "reviewer"]) $(i).value = "";
  for (const i of ["checked", "consent", "consent2"]) $(i).checked = false;
  $("notices").replaceChildren();
  $("marked").replaceChildren();
  $("draft").replaceChildren();
  $("ready").hidden = true;
  $("restored").hidden = true;
  $("rec").textContent = "Start recording";
  $("time").hidden = true;
  $("time").classList.remove("near");
  $("s1").classList.remove("recording");
  document.title = "Incident statements";
  $("s0").hidden = false;
  $("s2").hidden = $("s3").hidden = $("s4").hidden = true;
  consented("consent");
  showPhotos(); // hides the record step again and puts the photo hint back
  setStep(1);
  window.scrollTo(0, 0);
  await drop();
  syncClear();
}

async function askClear() {
  if (
    await ask(
      "The photos, their notes, the recording and the text will be gone. Statements that are already sealed stay where they are.",
      { title: "Clear this statement?", ok: "Clear", cancel: "Keep it", danger: true },
    )
  )
    clearAll();
}

// "Start over" and the Clear button do the same thing.
$("clear").onclick = askClear;
$("drop").onclick = askClear;
$("next").onclick = reload;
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
  keepSoon();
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
    $("count").textContent = r.statements.length
      ? String(r.statements.length)
      : "";
    $("count").hidden = !r.statements.length;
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
setStep(1);
syncAdd(); // with no photo yet, the empty card is the way in, not the button
(async () => {
  await setup();
  try {
    await restore();
  } catch (e) {
    // A draft that can't be read must never stop the page from working.
    await drop();
  }
  await list();
  // /#sealed comes from the Sealed link on the search page.
  if (location.hash === "#sealed") showTab("sealed");
})();
