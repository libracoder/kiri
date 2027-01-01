// parity: macos windows linux
// Settings → Domains → Ports: the routers' ports, on every system. Changing
// them sends setrouterports; a port an environment variable fixes can't be
// edited; a paused router says why; links carry a port that isn't 80 or 443.
const R = [];
const t = (name, fn) => { try { fn(); R.push("PASS " + name); } catch (e) { R.push("FAIL " + name + ": " + e.message); } };
const rpEvent = (http, https, extra = {}) => ({ type: "routerports",
  ...(extra.enabled !== undefined ? { enabled: extra.enabled } : {}),
  http: { port: http, default: 80, serving: true, env: null, ...(extra.http || {}) },
  https: { port: https, default: 443, serving: true, env: null, ...(extra.https || {}) } });
const domains = () => { prefs.tab = "domains"; show("settings"); };
const put = (id, v) => { const el = document.getElementById(id); el.value = v; el.dispatchEvent(new Event("input", { bubbles: true })); };
const items = [];

t("the list asks for the ports once the engine answers", () => {
  sent.length = 0; ui.rports = null; ui.rpAt = 0;
  kiri.on({ type: "lists", containers: [], images: [], volumes: [], networks: [] });
  if (!sent.some((m) => m.type === "routerports")) throw new Error("sent " + sent.map((m) => m.type).join(","));
});

kiri.on(rpEvent(80, 443));
domains();
for (const id of ["rp-http", "rp-https"]) if (document.getElementById(id)) items.push(`domains ports field ${id}`);
if (document.querySelector("#content [data-saverp]")) items.push("domains ports button");
if (document.querySelector('#content [data-rpon="0"]') && document.querySelector('#content [data-rpon="1"]')) items.push("domains on/off switch");

t("the boxes show the ports, and the button waits for a change", () => {
  if (document.getElementById("rp-http").value !== "80" || document.getElementById("rp-https").value !== "443") throw new Error("wrong values");
  if (!document.querySelector("#content [data-saverp]").disabled) throw new Error("button enabled with nothing changed");
});
t("a new port enables the button and sends both ports", () => {
  put("rp-http", "8080");
  const b = document.querySelector("#content [data-saverp]");
  if (b.disabled) throw new Error("still disabled");
  sent.length = 0;
  b.click();
  const m = sent.find((x) => x.type === "setrouterports");
  if (!m || m.value.http !== 8080 || m.value.https !== 443) throw new Error("sent " + JSON.stringify(sent));
});
t("the answer resets the boxes to what the engine has", () => {
  kiri.on(rpEvent(8080, 443));
  domains();
  if (document.getElementById("rp-http").value !== "8080") throw new Error("box shows " + document.getElementById("rp-http").value);
  if (!document.querySelector("#content [data-saverp]").disabled) throw new Error("button enabled");
  if (!/Names answer on 8080 and 443/.test(document.querySelector("#content .settings").textContent)) throw new Error("description keeps the old ports");
});
t("links carry a port that isn't the default", () => {
  if (!localUrl({ Labels: {} }, "web").endsWith("web.kiri.localhost:8080")) throw new Error(localUrl({ Labels: {} }, "web"));
  kiri.on(rpEvent(80, 443));
  if (!localUrl({ Labels: {} }, "web").endsWith("web.kiri.localhost")) throw new Error(localUrl({ Labels: {} }, "web"));
});
t("a port set by an environment variable can't be edited, and says so", () => {
  kiri.on(rpEvent(8880, 443, { http: { env: "KIRI_HTTP_PORT" } }));
  domains();
  if (!document.getElementById("rp-http").disabled) throw new Error("box editable");
  if (!document.querySelector("#content .rp-notes").textContent.includes("KIRI_HTTP_PORT")) throw new Error("no note");
});
t("a router a container moved aside says it's paused", () => {
  kiri.on(rpEvent(80, 443, { http: { running: true, serving: false } }));
  domains();
  if (!/paused: a container/.test(document.querySelector("#content .rp-notes").textContent)) throw new Error("no note");
});
t("a router that couldn't start says its port is in use", () => {
  kiri.on(rpEvent(80, 443, { http: { running: false, serving: false } }));
  domains();
  const n = document.querySelector("#content .rp-notes").textContent;
  if (!/off: port 80 is in use/.test(n) || /paused/.test(n)) throw new Error(n);
});
t("localUrl hides dead domain links when the router is off or paused, keeping published host ports", () => {
  const ctr = { Id: "c1", Names: ["/web"], Image: "nginx:alpine", State: "running", Status: "Up 1m", Created: 1,
    Ports: [{ IP: "0.0.0.0", PublicPort: 62720, PrivatePort: 80, Type: "tcp" }], Labels: {} };
  kiri.on({ type: "lists", containers: [ctr], images: [], volumes: [], networks: [] });
  show("containers");
  for (const state of [{ running: false, serving: false }, { running: true, serving: false }]) {
    kiri.on(rpEvent(80, 443, { http: state }));
    if (localUrl(ctr, "web") !== "") throw new Error("expected empty localUrl, got " + localUrl(ctr, "web"));
    if (document.querySelector(".sub-addr") || document.querySelector('[data-open*="kiri.local"]')) throw new Error("dead domain link rendered");
    if (!document.querySelector("#content").textContent.includes("62720")) throw new Error("published host port missing");
  }
  kiri.on(rpEvent(80, 443, { http: { running: true, serving: true } }));
  if (!localUrl(ctr, "web").endsWith("web.kiri.localhost")) throw new Error("restored localUrl: " + localUrl(ctr, "web"));
  if (!document.querySelector(".sub-addr")) throw new Error("domain link not restored");
  kiri.on({ type: "lists", containers: [], images: [], volumes: [], networks: [] });
});
t("turning container domains off sends enabled:false and hides active-router ports text", () => {
  kiri.on(rpEvent(80, 443, { enabled: true }));
  domains();
  sent.length = 0;
  document.querySelector('#content [data-rpon="0"]').click();
  const offMsg = sent.find((x) => x.type === "setrouterports");
  if (!offMsg || offMsg.value.enabled !== false) throw new Error("sent " + JSON.stringify(sent));
  kiri.on(rpEvent(80, 443, { enabled: false, http: { running: false, serving: false }, https: { running: false, serving: false } }));
  domains();
  const txt = document.querySelector("#content .settings").textContent;
  if (/in use/.test(txt) || /Names answer on/.test(txt)) throw new Error("contradictory text while disabled: " + txt);
  if (document.getElementById("rp-http") || document.querySelector("#content [data-saverp]")) throw new Error("ports controls shown while disabled");
  if (!/Off: ports 80 and 443 are free/.test(txt)) throw new Error("missing off description");
  sent.length = 0;
  document.querySelector('#content [data-rpon="1"]').click();
  const onMsg = sent.find((x) => x.type === "setrouterports");
  if (!onMsg || onMsg.value.enabled !== true) throw new Error("sent " + JSON.stringify(sent));
});
t("lists refreshes stale routerports after the cache window so CLI changes update links", () => {
  kiri.on(rpEvent(80, 443, { enabled: true }));
  ui.rpAt = Date.now() - 31000;
  sent.length = 0;
  kiri.on({ type: "lists", containers: [], images: [], volumes: [], networks: [] });
  if (!sent.some((m) => m.type === "routerports")) throw new Error("did not refresh routerports after 30s");
});
t("a late background refresh keeps in-flight port edits and reverting an edit does not stall refreshes", () => {
  kiri.on({ ...rpEvent(80, 443, { enabled: true }), saved: true });
  domains();
  // Focus and start typing 8080 while a periodic background refresh reply arrives.
  requestRouterPorts();
  const input = document.getElementById("rp-http");
  input.focus();
  put("rp-http", "8080");
  kiri.on({ ...rpEvent(80, 443, { enabled: true }), saved: false });
  if (document.activeElement?.id !== "rp-http") throw new Error("late refresh dropped keyboard focus");
  if (document.getElementById("rp-http").value !== "8080") throw new Error("late refresh cleared input");
  const b = document.querySelector("#content [data-saverp]");
  if (b.disabled) throw new Error("late refresh disabled Save");
  // Failed background refresh followed by recovery keeps the in-flight draft.
  requestRouterPorts();
  kiri.on({ type: "routerports", error: "temporary timeout", saved: false });
  requestRouterPorts();
  kiri.on({ ...rpEvent(80, 443, { enabled: true }), saved: false });
  if (document.getElementById("rp-http").value !== "8080") throw new Error("recovery after failed refresh lost draft");
  if (document.querySelector("#content [data-saverp]").disabled) throw new Error("recovery disabled Save");
  // Start a background refresh, then Save 8080; a stale reply from that earlier refresh must not revert 8080 to 80.
  requestRouterPorts();
  sent.length = 0;
  document.querySelector("#content [data-saverp]").click();
  const m = sent.find((x) => x.type === "setrouterports");
  if (!m || m.value.http !== 8080 || m.value.https !== 443) throw new Error("Save sent wrong port after late refresh: " + JSON.stringify(sent));
  kiri.on({ ...rpEvent(8080, 443, { enabled: true }), saved: true });
  kiri.on({ ...rpEvent(80, 443, { enabled: true }), saved: false });
  if (ui.rports.http.port !== 8080 || document.getElementById("rp-http").value !== "8080") throw new Error("stale background reply reverted saved port");
  // Stale background response after Off must not re-enable domains or restore dead links.
  requestRouterPorts();
  document.querySelector('#content [data-rpon="0"]').click();
  kiri.on({ ...rpEvent(8080, 443, { enabled: false, http: { running: false, serving: false }, https: { running: false, serving: false } }), saved: true });
  kiri.on({ ...rpEvent(8080, 443, { enabled: true, http: { running: true, serving: true }, https: { running: true, serving: true } }), saved: false });
  if (ui.rports.enabled !== false || localUrl({ Labels: {} }, "web") !== "") throw new Error("stale background reply re-enabled domains");
  // Failed background refresh (even consecutive ones) after confirmed Off must not restore dead links.
  requestRouterPorts();
  kiri.on({ type: "routerports", error: "timeout 1", saved: false });
  kiri.on({ type: "routerports", error: "timeout 2", saved: false });
  if (localUrl({ Labels: {} }, "web") !== "") throw new Error("failed background refresh restored dead links after Off");
  // Unsaved edit with NO request in flight (even after leaving Domains) must still poll on lists so CLI Off updates links.
  kiri.on({ ...rpEvent(80, 443, { enabled: true }), saved: true });
  domains();
  put("rp-http", "8080");
  show("containers");
  ui.rpAt = Date.now() - 31000;
  sent.length = 0;
  kiri.on({ type: "lists", containers: [], images: [], volumes: [], networks: [] });
  if (!sent.some((m) => m.type === "routerports")) throw new Error("unsaved edit stalled periodic refresh");
  kiri.on({ ...rpEvent(80, 443, { enabled: false, http: { running: false, serving: false }, https: { running: false, serving: false } }), saved: false });
  if (localUrl({ Labels: {} }, "web") !== "" || Object.keys(ui.rpDraft).length) throw new Error("CLI disable did not clear draft and links");
  // Edit 80 -> 800 -> 80, then CLI changes port to 8888: reverted draft must clear and show 8888 with Save disabled.
  kiri.on({ ...rpEvent(80, 443, { enabled: true }), saved: true });
  domains();
  put("rp-http", "800");
  put("rp-http", "80");
  ui.rpAt = Date.now() - 31000;
  sent.length = 0;
  kiri.on({ type: "lists", containers: [], images: [], volumes: [], networks: [] });
  if (!sent.some((m) => m.type === "routerports")) throw new Error("reverted draft stalled periodic refresh");
  kiri.on({ ...rpEvent(8888, 443, { enabled: true }), saved: false });
  if (document.getElementById("rp-http").value !== "8888" || !document.querySelector("#content [data-saverp]").disabled) {
    throw new Error("reverted draft hid CLI port change: " + document.getElementById("rp-http").value);
  }
});
t("with no engine, the row says to start Kiri", () => {
  kiri.on({ type: "routerports", error: "connection refused" });
  domains();
  if (document.getElementById("rp-http")) throw new Error("boxes shown");
  if (!/Start Kiri/.test(document.querySelector("#content .settings").textContent)) throw new Error("no hint");
});
report([...R, ...items.map((x) => "ITEM " + x)]);
