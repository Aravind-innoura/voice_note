f.onsubmit = async (e) => {
  e.preventDefault();
  const r = await fetch("login", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ code: c.value }),
  });
  if (r.ok) location.reload();
  else m.textContent = (await r.json()).error;
};
