// Volumes and Networks used-by columns: the containers using each one, a box
// and count per state, their names in the tooltip, and "not in use" for none.
const R = [];
const t = (name, fn) => { try { fn(); R.push("PASS " + name); } catch (e) { R.push("FAIL " + name + ": " + e.message); } };
const eq = (a, b, m) => { if (JSON.stringify(a) !== JSON.stringify(b)) throw new Error(m + ": got " + JSON.stringify(a) + " want " + JSON.stringify(b)); };
const C = (id, name, state, o = {}) => ({ Id: id, Names: ["/" + name], Image: "x", ImageID: "sha256:img", State: state, Status: state === "running" ? "Up 1 hour" : "Exited (0)", Created: 1, Ports: [], Labels: {}, Mounts: o.mounts || [], NetworkSettings: { Networks: o.nets || {} } });
const V = (name) => ({ Name: name, Driver: "local", CreatedAt: new Date(Date.now() - 3600e3).toISOString(), Labels: {} });
const N = (id, name) => ({ Id: id, Name: name, Driver: "bridge", IPAM: { Config: [{ Subnet: "172.18.0.0/16" }] } });
const mount = (name) => ({ Type: "volume", Name: name, Source: "/vol/" + name, Destination: "/data", Driver: "local", RW: true });
kiri.on({ type: "lists",
  containers: [
    C("r1", "web", "running", { mounts: [mount("data")], nets: { app: {} } }),
    C("s1", "db", "exited", { mounts: [mount("data"), { Type: "bind", Source: "/src", Destination: "/src" }], nets: { app: {}, bridge: {} } }),
  ],
  images: [], volumes: [V("data"), V("spare")], networks: [N("n1", "app"), N("n2", "idle"), N("n3", "bridge")] });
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
t("a volume no container mounts is not in use", () => {
  const c = cell("spare");
  eq([c.querySelectorAll(".cube").length, c.querySelector(".cube").classList.contains("off"), c.textContent.trim(), c.title], [1, true, "not in use", ""], "cell");
});
t("Used by sorts by how many containers use it", () => {
  const th = document.querySelector('#content thead th[data-sort="used"]');
  if (!th) throw new Error("missing sortable Used by header");
  th.click();
  eq([...document.querySelectorAll("#content tbody tr")].map((r) => r.dataset.key), ["data", "spare"], "descending");
  document.querySelector('#content thead th[data-sort="used"]').click();
  eq([...document.querySelectorAll("#content tbody tr")].map((r) => r.dataset.key), ["spare", "data"], "ascending");
});

show("networks");
t("Networks: a Used by column sits between Driver and Subnet", () => {
  eq([...document.querySelectorAll("#content thead th:not(.ck)")].map((th) => th.textContent.trim()).filter(Boolean).slice(0, 4), ["Name", "Driver", "Used by", "Subnet"], "head");
});
t("a network counts the containers attached by name", () => {
  eq(cell("n1").querySelector(".l1").textContent.trim(), "2 containers", "app");
  eq(groups("n1"), [["run", "1"], ["stop", "1"]], "running and stopped");
  eq(cell("n1").title, "1 running container · 1 stopped container · used by web, db", "tooltip with their names");
  eq(cell("n3").querySelector(".l1").textContent.trim(), "1 container", "bridge, db only");
  eq(cell("n2").textContent.trim(), "not in use", "idle");
});
report(R);
