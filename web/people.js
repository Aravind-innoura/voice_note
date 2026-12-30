const $ = (i) => document.getElementById(i),
  ROLES = {
    recorder: "Recorder: takes statements, sees only their own",
    investigator: "Investigator: reads and searches all statements",
    manager: "Manager: also adds people",
  };
function el(t, c, s) {
  const e = document.createElement(t);
  if (c) e.className = c;
  if (s !== undefined) e.textContent = s;
  return e;
}
function options(select, chosen) {
  for (const [value, text] of Object.entries(ROLES)) {
    const o = el("option", "", text);
    o.value = value;
    select.append(o);
  }
  select.value = chosen;
  return select;
}
async function api(path, body) {
  let r;
  try {
    r = await fetch(path, {
      method: body ? "POST" : "GET",
      headers: { "X-Statement": "1", "Content-Type": "application/json" },
      body: body && JSON.stringify(body),
    });
  } catch (e) {
    throw Error("The server did not answer. Check the network and try again.");
  }
  if (r.status === 401) location.reload();
  const j = await r.json();
  if (!r.ok) throw Error(j.error);
  return j;
}
// Do something, show what went wrong or the new password, and the new list
async function act(path, body, name) {
  $("err").hidden = $("told").hidden = true;
  let good = true;
  try {
    const r = await api(path, body);
    if (r.password) {
      $("told").replaceChildren(
        "Password for " + name + ", for one login: ",
        el("b", "", r.password),
        ". Give it to them in person. It is not shown again.",
      );
      $("told").hidden = false;
      $("told").scrollIntoView({ block: "nearest" });
    }
  } catch (e) {
    good = false;
    $("err").textContent = e.message;
    $("err").hidden = false;
  }
  await list();
  return good;
}
async function list() {
  let r;
  try {
    r = await api("/api/people");
  } catch (e) {
    $("err").textContent = e.message;
    $("err").hidden = false;
    return;
  }
  $("list").replaceChildren(
    ...r.people.map((p) => {
      const li = el("li"),
        path = "/api/people/" + encodeURIComponent(p.login),
        row = el("div", "row"),
        role = options(el("select"), p.role),
        reset = el("button", "plain", "New password"),
        turn = el("button", "plain", p.active ? "Turn off" : "Turn on");
      li.append(
        el("b", "", p.name),
        el(
          "div",
          "soft",
          p.login +
            (p.active ? "" : ", turned off") +
            (p.active && p.temporary ? ", has not logged in yet" : ""),
        ),
      );
      role.setAttribute("aria-label", "Role of " + p.name);
      role.onchange = () => act(path, { role: role.value }, p.name);
      reset.onclick = () =>
        confirm("Give " + p.name + " a new password? The old one stops working.") &&
        act(path, { reset: true }, p.name);
      turn.onclick = () => act(path, { active: !p.active }, p.name);
      reset.hidden = !p.active;
      row.append(reset, turn);
      li.append(role, row);
      return li;
    }),
  );
}
options($("role"), "recorder");
$("add").onsubmit = async (e) => {
  e.preventDefault();
  const body = {};
  for (const i of ["name", "login", "role"]) body[i] = $(i).value;
  if (await act("/api/people", body, body.name)) $("add").reset();
};
list();
