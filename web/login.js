// For the page to log in, and the one to add the first manager
const $ = (i) => document.getElementById(i),
  form = $("f"),
  say = (t) => ($("m").textContent = t);
const choose = (on) => {
  $("change").checked = on;
  $("new").hidden = !on;
  $("new_password").required = $("repeat").required = on;
};
if ($("change")) $("change").onchange = () => choose($("change").checked);
form.onsubmit = async (e) => {
  e.preventDefault();
  say("");
  const body = {};
  for (const i of ["code", "name", "login", "password"])
    if ($(i)) body[i] = $(i).value;
  if ($("change") && $("change").checked)
    body.new_password = $("new_password").value;
  const last = $("change") ? body.new_password : body.password;
  if (last !== undefined && last !== $("repeat").value) {
    say("The two new passwords are not the same.");
    return;
  }
  const button = form.querySelector("button");
  button.disabled = true;
  try {
    const r = await fetch(form.dataset.to, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(body),
      }),
      answer = await r.json();
    if (!r.ok) say(answer.error);
    else if (answer.change) {
      choose(true);
      say("Choose your own password now. The one you were given works only once.");
      $("new_password").focus();
    } else location.reload();
  } catch (e) {
    say("The server did not answer. Check the network and try again.");
  } finally {
    button.disabled = false;
  }
};
