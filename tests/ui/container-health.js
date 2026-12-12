// parity: macos windows linux
// A running container's health check shows beside its uptime (#1312): the
// engine puts it in Status as `docker ps` does, and the window keeps it, with
// a yellow dot while it starts and red once it fails. Without one, or paused,
// the state reads as before.
const R = [];
const t = (name, fn) => { try { fn(); R.push("PASS " + name); } catch (e) { R.push("FAIL " + name + ": " + e.message); } };
const eq = (a, b, m) => { if (JSON.stringify(a) !== JSON.stringify(b)) throw new Error(m + ": got " + JSON.stringify(a) + " want " + JSON.stringify(b)); };

const nowS = Date.now() / 1000;
const ctr = (Id, Status, State = "running") => ({ Id, Names: ["/" + Id], Image: "postgres", State, Status, KiriStartedAt: nowS - 120, Created: nowS - 600, Ports: [], Labels: {} });
ui.containers = [
  ctr("starting", "Up 2 minutes (health: starting)"),
  ctr("healthy", "Up 2 minutes (healthy)"),
  ctr("sick", "Up 2 minutes (unhealthy)"),
  ctr("plain", "Up 2 minutes"),
  ctr("held", "Up 2 minutes (Paused)", "paused"),
];
show("containers");
const pill = (id) => document.querySelector(`#content .pill[data-live="${id}"]`);
const seen = (id) => { const p = pill(id); return [p.textContent, [...p.classList].filter((c) => c.startsWith("h-"))]; };

t("the list shows each health check's state", () => {
  eq(seen("starting"), ["Up 2 min · starting", ["h-starting"]], "starting");
  eq(seen("healthy"), ["Up 2 min · healthy", ["h-healthy"]], "healthy");
  eq(seen("sick"), ["Up 2 min · unhealthy", ["h-unhealthy"]], "unhealthy");
});

t("no health check, or paused: as before", () => {
  eq(seen("plain"), ["Up 2 min", []], "no health check");
  eq(seen("held"), ["Up 2 min (Paused)", []], "paused");
});

t("yellow while it starts, red once it fails", () => {
  const dot = (id) => getComputedStyle(pill(id), "::before").backgroundColor;
  const css = (v) => { const s = document.createElement("span"); s.style.color = `var(${v})`; document.body.append(s); const c = getComputedStyle(s).color; s.remove(); return c; };
  eq(dot("starting"), css("--sun"), "starting");
  eq(dot("sick"), css("--red"), "unhealthy");
  eq(dot("healthy"), css("--moss"), "healthy");
});

t("the container's page shows it too", () => {
  document.querySelector('[data-detail="sick"]').click();
  const p = document.querySelector(`.pill[data-live="sick"]`);
  eq([p.textContent, p.classList.contains("h-unhealthy")], ["Up 2 min · unhealthy", true], "page");
});

report(R);
