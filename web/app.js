const $ = (i) => document.getElementById(i),
  H = { "X-Statement": "1", "Content-Type": "application/json" };
let wav, url, id, recorder, timer, checking;
const fail = (m) => {
  $("err").textContent = m;
  $("err").hidden = !m;
  if (m) $("err").scrollIntoView({ block: "nearest" });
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
$("consent").onchange = () => {
  $("rec").disabled = !$("consent").checked || !canRecord;
  $("pick").disabled = !$("consent").checked;
};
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
$("rec").onclick = async () => {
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
    t0 = Date.now();
  recorder = new MediaRecorder(stream);
  recorder.ondataavailable = (e) => parts.push(e.data);
  recorder.onstop = () => {
    clearInterval(timer);
    stream.getTracks().forEach((t) => t.stop());
    $("rec").textContent = "Start recording";
    $("time").hidden = true;
    $("pick").disabled = false;
    const type = recorder.mimeType;
    recorder = null;
    use(new Blob(parts, { type }));
  };
  recorder.start();
  $("rec").textContent = "Stop recording";
  $("ready").hidden = true;
  $("pick").disabled = true;
  $("time").textContent = "0:00";
  $("time").hidden = false;
  timer = setInterval(() => {
    const s = Math.floor((Date.now() - t0) / 1000);
    $("time").textContent =
      Math.floor(s / 60) + ":" + String(s % 60).padStart(2, "0");
    if (s >= 300 && recorder) recorder.stop();
  }, 250);
};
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
    const r = await api(
      "api/statements?choice=" + encodeURIComponent($("language").value),
      {
        method: "POST",
        headers: { "X-Statement": "1", "Content-Type": "audio/wav" },
        body: wav,
      },
    );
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
    $("consent").onchange();
  } finally {
    $("wait").hidden = true;
  }
};
// Photos stay on the tablet until sealing, as the camera made them
const photos = [];
let sealing = false;
function showPhotos() {
  $("photos").replaceChildren(
    ...photos.map((p, i) => {
      const f = el("figure"),
        b = el("button", "plain", "Remove");
      p.small.setAttribute("role", "img");
      p.small.setAttribute("aria-label", "Photo " + (i + 1));
      b.setAttribute("aria-label", "Remove photo " + (i + 1));
      b.disabled = sealing;
      b.onclick = () => {
        photos.splice(i, 1);
        showPhotos();
      };
      f.append(p.small, b);
      return f;
    }),
  );
  $("photos").hidden = !photos.length;
  $("snap").disabled = $("choose").disabled = sealing || photos.length >= 10;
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
      photos.push({ blob, small });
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
function hear(t) {
  const a = $("play2");
  a.currentTime = Math.max(0, t[0] / 1000 - 0.7);
  until = t[1] / 1000 + 0.7;
  a.play();
}
$("play2").ontimeupdate = () => {
  if (until && $("play2").currentTime >= until) {
    until = 0;
    $("play2").pause();
  }
};
async function check() {
  const text = $("text").value;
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
  if (text !== $("text").value) return;
  // The server counts characters, JavaScript counts UTF-16 units
  const c = Array.from(text),
    m = $("marked");
  m.replaceChildren();
  let p = 0;
  $("tap").hidden = !r.flags.some((f) => f[3]);
  for (const [a, b, k, t] of r.flags) {
    const w = el("mark", k, c.slice(a, b).join(""));
    p < a && m.append(c.slice(p, a).join(""));
    m.append(w);
    p = b;
    if (t) {
      w.tabIndex = 0;
      w.setAttribute("role", "button");
      w.onclick = () => hear(t);
      w.onkeydown = (e) => {
        if (e.key === "Enter" || e.key === " ") {
          e.preventDefault();
          hear(t);
        }
      };
    }
  }
  m.append(c.slice(p).join(""));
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
  if (confirm("Discard this recording and its text?")) location.reload();
};
async function setup() {
  try {
    const r = await api("api/setup");
    $("demo").hidden = !r.choices.some((c) => c.model === "demo");
    $("language").replaceChildren(
      ...r.choices.map((c) => {
        const o = el("option", "", c.label);
        o.value = c.model + "/" + c.language;
        return o;
      }),
    );
    let last;
    try {
      last = localStorage.getItem("language");
    } catch (e) {}
    $("language").value =
      [last, r.chosen].find((v) =>
        [...$("language").options].some((o) => o.value === v),
      ) || $("language").options[0].value;
    $("spoken").hidden = r.choices.length < 2;
  } catch (e) {
    fail(e.message);
  }
}
$("language").onchange = () => {
  try {
    localStorage.setItem("language", $("language").value);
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
