// parity: macos windows linux
// Live container PTY session lifecycle across tab switches, breadcrumbs, and container switching (#1175).
const results = [];
const test = (name, fn) => {
  try { fn(); results.push("PASS " + name); }
  catch (e) { results.push("FAIL " + name + ": " + e.message); }
};
const eq = (a, b, m) => {
  if (JSON.stringify(a) !== JSON.stringify(b)) {
    throw new Error(m + ": got " + JSON.stringify(a) + " want " + JSON.stringify(b));
  }
};
const ok = (cond, m) => { if (!cond) throw new Error(m); };
const click = (el) => el.dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true }));
const cterms = (name) => sent.filter((s) => s.type === "cterm" && s.name === name);

const C = (id, name = id, project = "", service = "") => ({
  Id: id,
  Names: ["/" + name],
  Image: "redis:alpine",
  State: "running",
  Status: "Up 1 hour",
  Created: 1,
  Ports: [],
  Labels: project ? { "com.docker.compose.project": project, "com.docker.compose.service": service } : {},
});
const svc = (name) => ({ name, image: "redis:alpine", build: "", ports: [], volumes: [], depends: [], networks: ["default"], kinds: [] });

const ctrs = [
  C("redis"),
  C("web"),
  C("cmp-api", "shop-api-1", "shop", "api"),
  C("cmp-db", "shop-db-1", "shop", "db"),
];
ui.vm = "running";
kiri.on({ type: "lists", containers: ctrs, images: [], volumes: [], networks: [] });
kiri.on({
  type: "composeprojects",
  logos: {},
  projects: [{
    name: "shop",
    dir: "/w/shop",
    files: ["/w/shop/compose.yaml"],
    readable: true,
    services: [svc("api"), svc("db")],
    containers: [
      { service: "api", id: "cmp-api", name: "shop-api-1", image: "redis:alpine", state: "running", status: "Up 1 hour" },
      { service: "db", id: "cmp-db", name: "shop-db-1", image: "redis:alpine", state: "running", status: "Up 1 hour" },
    ],
  }],
});

const terminal = (id) => { openDetail(id); setTab("terminal"); };

show("containers");
terminal("redis");

test("switching detail tabs within the same container keeps its live PTY session intact", () => {
  const sid = ct.sid;
  const opens = cterms("open").length;
  ok(sid && ct.containerId === "redis", "redis session started");
  setTab("logs");
  setTab("overview");
  setTab("terminal");
  eq(ct.sid, sid, "session id preserved across detail tabs");
  eq(cterms("open").length, opens, "no duplicate cterm open on tab switch");
  eq(cterms("close").some((s) => s.id === sid), false, "session not closed on tab switch");
});

test("leaving a container closes its PTY session cleanly and reopening starts a fresh one", () => {
  const oldSid = ct.sid;
  click(document.querySelector("#title [data-back]"));
  eq(ui.detail, null, "Containers breadcrumb closed detail");
  eq(ct.sid, null, "ct.sid cleared on closeDetail");
  ok(cterms("close").some((s) => s.id === oldSid), "old session closed when leaving detail");

  terminal("redis");
  ok(ct.sid && ct.sid !== oldSid && ct.containerId === "redis", "reopening started fresh session");
});

test("Compose service Terminal opens its own isolated PTY session and cleans up on breadcrumb navigation (#1175)", () => {
  show("compose");
  cmpOpen("shop");
  click(document.querySelector('#content [data-cmptab="services"]'));
  click(document.querySelector('#content table[data-view=cmpsvcs] tr[data-key="cmp-api"] [data-detail]'));
  setTab("terminal");
  const apiSid = ct.sid;
  ok(apiSid && ct.containerId === "cmp-api", "Compose service session started for cmp-api");

  click(document.querySelector("#title [data-cmpback]"));
  eq([ui.view, ui.detail, cmp.open, ct.sid], ["compose", null, null, null], "back on Compose list with session closed");
  ok(cterms("close").some((s) => s.id === apiSid), "Compose session closed via Compose breadcrumb");

  click(document.querySelector('#content tr[data-key="cmp-db"] [data-detail]'));
  setTab("terminal");
  const dbSid = ct.sid;
  ok(dbSid && dbSid !== apiSid && ct.containerId === "cmp-db", "distinct session opened for cmp-db");

  click(document.querySelector('#title [data-cdproj="shop"]'));
  eq([ui.view, ui.detail, cmp.open, ct.sid], ["compose", null, "shop", null], "project breadcrumb closed cmp-db session");
  ok(cterms("close").some((s) => s.id === dbSid), "cmp-db session closed via project breadcrumb");
});

test("switching directly between containers closes the previous PTY session", () => {
  show("containers");
  terminal("web");
  const webSid = ct.sid;
  terminal("redis");
  ok(ct.sid && ct.sid !== webSid && ct.containerId === "redis", "switched to redis session");
  ok(cterms("close").some((s) => s.id === webSid), "previous web session closed");
});

test("stopping and restarting a container while on another tab opens a fresh shell on return", () => {
  const beforeSid = ct.sid;
  setTab("overview");
  kiri.on({ type: "lists", containers: ctrs.map((c) => (c.Id === "redis" ? { ...c, State: "exited" } : c)), images: [], volumes: [], networks: [] });
  eq(ct.sid, null, "session closed when container stopped on Overview tab");
  ok(cterms("close").some((s) => s.id === beforeSid), "close sent for stopped container");
  kiri.on({ type: "lists", containers: ctrs, images: [], volumes: [], networks: [] });
  setTab("terminal");
  ok(ct.sid && ct.sid !== beforeSid && !ct.exited, "returning to Terminal after restart opened fresh session");
});

report(results);
