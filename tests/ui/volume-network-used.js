// parity: macos windows linux
// Volumes and Networks used-by columns: the containers using each one, a box
// and count per state, their names in the tooltip, and "not in use" for none.
const R = [];
const t = (name, fn) => { try { fn(); R.push("PASS " + name); } catch (e) { R.push("FAIL " + name + ": " + e.message); } };
const eq = (a, b, m) => { if (JSON.stringify(a) !== JSON.stringify(b)) throw new Error(m + ": got " + JSON.stringify(a) + " want " + JSON.stringify(b)); };
const C = (id, name, state, o = {}) => ({
  Id: id,
  Names: ["/" + name],
  Image: "x",
  ImageID: "sha256:img",
  State: state,
  Status: state === "running" ? "Up 1 hour" : `Exited (${o.code ?? 0})`,
  Created: 1,
  Ports: [],
  Labels: o.labels || {},
  Mounts: o.mounts || [],
  NetworkSettings: { Networks: o.nets || {} },
});
const V = (name) => ({ Name: name, Driver: "local", CreatedAt: new Date(Date.now() - 3600e3).toISOString(), Labels: {} });
const N = (id, name) => ({ Id: id, Name: name, Driver: "bridge", IPAM: { Config: [{ Subnet: "172.18.0.0/16" }] } });
const mount = (name) => ({ Type: "volume", Name: name, Source: "/vol/" + name, Destination: "/data", Driver: "local", RW: true });
const ANON = "a".repeat(64);
const SPECIAL = 'worker<1>&"q"\'';

kiri.on({
  type: "lists",
  containers: [
    C("r1", "web", "running", { mounts: [mount("data")], nets: { proj_default: { NetworkID: "n1" }, bridge: { NetworkID: "n3" } }, labels: { "com.docker.compose.project": "proj" } }),
    C("s1", "db", "exited", { mounts: [mount("data"), { Type: "bind", Source: "/src", Destination: "/src" }], nets: { proj_default: { NetworkID: "n1" } }, labels: { "com.docker.compose.project": "proj" } }),
    C("f1", SPECIAL, "exited", { code: 2, mounts: [mount(ANON)], nets: { "by-key": { NetworkID: "n4" } } }),
  ],
  images: [],
  volumes: [V("data"), V(ANON), V("spare")],
  networks: [N("n1", "proj_default"), N("n2", "idle"), N("n3", "bridge"), N("n4", "ext_net")],
});
const row = (k) => document.querySelector(`#content tr[data-key="${k}"]`);
const cell = (k) => row(k).querySelector("td.used");
const groups = (k) => [...cell(k).querySelectorAll(".l2 > span")].map((s) => [s.querySelector(".cube").classList[1], s.textContent.trim()]);

show("volumes");
t("Volumes: a Used by column sits between Driver and Size", () => {
  eq([...document.querySelectorAll("#content thead th:not(.ck)")].map((th) => th.textContent.replace(/[↑↓]/g, "").trim()).filter(Boolean).slice(0, 4), ["Name", "Driver", "Used by", "Size"], "head");
});
t("a volume in use counts its containers, a box and count per state", () => {
  eq(cell("data").querySelector(".l1").textContent.trim(), "2 containers", "top line");
  eq(groups("data"), [["run", "1"], ["stop", "1"]], "running and stopped");
  eq(cell("data").title, "1 running container · 1 stopped container · used by web, db", "tooltip with their names");
});
t("anonymous volumes match by Name and special container names are escaped in tooltips", () => {
  eq(cell(ANON).querySelector(".l1").textContent.trim(), "1 container", "anonymous volume count");
  eq(groups(ANON), [["fail", "1"]], "failed state");
  eq(cell(ANON).querySelectorAll("script").length, 0, "no script injected");
  eq(cell(ANON).title, `1 failed container · used by ${SPECIAL}`, "tooltip preserves special chars safely");
});
t("a volume no container mounts is not in use", () => {
  const c = cell("spare");
  eq([c.querySelectorAll(".cube").length, c.querySelector(".cube").classList.contains("off"), c.textContent.trim(), c.title], [1, true, "not in use", ""], "cell");
});
t("Used by sorts by how many containers use it", () => {
  const th = document.querySelector('#content thead th[data-sort="used"]');
  if (!th) throw new Error("missing sortable Used by header");
  th.click();
  eq([...document.querySelectorAll("#content tbody tr")].map((r) => r.dataset.key), ["data", ANON, "spare"], "descending");
  document.querySelector('#content thead th[data-sort="used"]').click();
  eq([...document.querySelectorAll("#content tbody tr")].map((r) => r.dataset.key), ["spare", ANON, "data"], "ascending");
});

show("networks");
t("Networks: a Used by column sits between Driver and Subnet", () => {
  eq([...document.querySelectorAll("#content thead th:not(.ck)")].map((th) => th.textContent.trim()).filter(Boolean).slice(0, 4), ["Name", "Driver", "Used by", "Subnet"], "head");
});
t("a network counts containers attached by name, across multiple networks, or by NetworkID", () => {
  eq(cell("n1").querySelector(".l1").textContent.trim(), "2 containers", "compose network");
  eq(groups("n1"), [["run", "1"], ["stop", "1"]], "running and stopped");
  eq(cell("n1").title, "1 running container · 1 stopped container · used by web, db", "tooltip with their names");
  eq(cell("n3").querySelector(".l1").textContent.trim(), "1 container", "secondary bridge network on web");
  eq(cell("n3").title, "1 running container · used by web", "secondary network tooltip");
  eq(cell("n4").querySelector(".l1").textContent.trim(), "1 container", "matched by NetworkID");
  eq(cell("n4").title, `1 failed container · used by ${SPECIAL}`, "special name escaped on network tooltip");
  eq(cell("n2").textContent.trim(), "not in use", "idle");
});
for (const v of ["volumes", "networks"]) {
  show(v);
  for (const th of document.querySelectorAll("#content thead th:not(.ck)")) {
    const h = th.textContent.replace(/[↑↓]/g, "").trim();
    if (h) R.push(`ITEM column ${v}: ${h}`);
  }
}
report(R);
