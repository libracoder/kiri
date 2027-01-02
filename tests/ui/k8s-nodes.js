// Settings -> Kubernetes + Pods + Containers: multi-node k3s (#1225):
// Nodes select (1..5), cluster node list, scale-down confirmation sending
// force: true, Restarting overlay skipped for worker-only 2 <-> 3 scaling,
// Pods Node column + group colspan shown only for multi-node, memory warning
// scaling per worker, and worker container protection in Containers.
const R = [];
const t = (name, fn) => { try { fn(); R.push("PASS " + name); } catch (e) { R.push("FAIL " + name + ": " + e.message); } };
const eq = (a, b, what) => { if (JSON.stringify(a) !== JSON.stringify(b)) throw new Error(`${what}: got ${JSON.stringify(a)}, want ${JSON.stringify(b)}`); };

ui.vm = "running";
ui.mem = { ceiling: 2600, used: 1200 };
const serverC = {
  Id: "k8s-srv", Names: ["/kiri-k8s"], Image: "rancher/k3s:v1.37.1-k3s1",
  State: "running", Status: "Up 5 minutes", Ports: [],
  Labels: { "dev.kiri.k8s": "1", "dev.kiri.k8s.role": "server" },
  KiriStartedAt: Date.now() / 1000 - 300,
};
const worker1C = {
  Id: "k8s-w1", Names: ["/kiri-k8s-worker-1"], Image: "rancher/k3s:v1.37.1-k3s1",
  State: "running", Status: "Up 5 minutes", Ports: [],
  Labels: { "dev.kiri.k8s": "1", "dev.kiri.k8s.role": "worker" },
};
const userC = {
  Id: "app-1", Names: ["/web"], Image: "nginx:alpine",
  State: "running", Status: "Up 5 minutes", Ports: [], Labels: {},
};
ui.containers = [serverC, worker1C, userC];
ui.allContainers = [...ui.containers];

const singleNodeEvt = {
  type: "k8s", state: "running", ready: true, context: "kiri", port: 6443, want_port: 6443,
  config: { lan: false, tls_san: [] },
  nodes: [{ name: "kiri", role: "control-plane", ready: true, version: "v1.37.1+k3s1" }],
  pods: [{ ns: "default", name: "web-1", node: "kiri", status: "Running", phase: "Running", ready: "1/1", allReady: true, restarts: 0, created: "2026-10-28T00:00:00Z", containers: [{ name: "c", image: "nginx", ready: true, restarts: 0, state: "running" }] }],
  services: [],
};

const multiNodeEvt = {
  type: "k8s", state: "running", ready: true, context: "kiri", port: 6443, want_port: 6443,
  config: { lan: false, tls_san: [], nodes: 3 },
  nodes: [
    { name: "kiri", role: "control-plane", ready: true, version: "v1.37.1+k3s1" },
    { name: "kiri-worker-1", role: "worker", ready: true, version: "v1.37.1+k3s1" },
    { name: "kiri-worker-2", role: "worker", ready: false, version: "v1.37.1+k3s1" },
  ],
  pods: [
    { ns: "default", name: "web-1", node: "kiri-worker-1", status: "Running", phase: "Running", ready: "1/1", allReady: true, restarts: 0, created: "2026-10-28T00:00:00Z", containers: [{ name: "c", image: "nginx", ready: true, restarts: 0, state: "running" }] },
  ],
  services: [],
};

t("Single-node Pods omits Node column and keeps 1-node memory threshold", () => {
  kiri.on(singleNodeEvt);
  show("pods");
  const cols = [...document.querySelectorAll("#content thead th")].map((x) => x.textContent.trim());
  if (cols.includes("Node")) throw new Error("Node column shown for single node: " + cols.join(","));
  if (document.querySelector(".kmem")) throw new Error("2600 MiB VM should not warn for 1-node (2048 MiB)");
});

t("Multi-node Pods adds Node column with matching group colspan and scales memory warning", () => {
  kiri.on(multiNodeEvt);
  show("pods");
  const cols = [...document.querySelectorAll("#content thead th")].map((x) => x.textContent.trim());
  if (!cols.includes("Node")) throw new Error("Node column missing for multi-node: " + cols.join(","));
  const grpTd = document.querySelector("tr.group td[colspan]");
  const expectedColspan = (shareOn() ? 6 : 5) + 1;
  eq(Number(grpTd.getAttribute("colspan")), expectedColspan, "group row colspan");
  if (!document.body.textContent.includes("kiri-worker-1")) throw new Error("worker node name missing in pod row");
  if (!document.querySelector(".kmem")) throw new Error("2600 MiB VM must warn for 3-node cluster (3072 MiB)");
});

t("Settings -> Kubernetes renders Nodes select and cluster node list", () => {
  prefs.tab = "kubernetes";
  show("settings");
  const sel = document.getElementById("k8s-nodes");
  if (!sel) throw new Error("missing #k8s-nodes select");
  eq([...sel.options].map((o) => o.value), ["1", "2", "3", "4", "5"], "select options 1..5");
  eq(sel.value, "3", "selected value matches config.nodes");
  const rows = document.querySelectorAll("[data-k8snodes] .knode");
  eq(rows.length, 3, "3 nodes rendered in list");
  if (!rows[0].textContent.includes("Control plane") || !rows[0].textContent.includes("Ready")) {
    throw new Error("control plane row missing role/Ready: " + rows[0].textContent);
  }
  if (!rows[2].textContent.includes("Worker") || !rows[2].textContent.includes("Not ready")) {
    throw new Error("worker 2 row missing Worker/Not ready: " + rows[2].textContent);
  }
});

t("Worker-only scale up (3 -> 4) skips full Restarting overlay and sends nodes: 4", () => {
  k8s.op = "";
  const before = sent.length;
  const sel = document.getElementById("k8s-nodes");
  sel.value = "4";
  sel.dispatchEvent(new Event("change", { bubbles: true }));
  const msg = sent.slice(before).find((m) => m.cmd === "k8s" && m.action === "set");
  if (!msg) throw new Error("k8s set not sent");
  eq(msg.value.nodes, 4, "sent nodes=4");
  if (ui.restarting?.kind === "k8s") throw new Error("worker-only scale should not trigger full Restarting overlay");
  kiri.on({ type: "k8sop", op: "set", state: "done", port: 6443, want_port: 6443 });
});

t("Scale down (3 -> 2) opens confirmation; Cancel reverts and Confirm sends force: true", () => {
  kiri.on(multiNodeEvt);
  prefs.tab = "kubernetes";
  show("settings");
  const sel = document.getElementById("k8s-nodes");
  const before = sent.length;
  sel.value = "2";
  sel.dispatchEvent(new Event("change", { bubbles: true }));
  const dlg = document.querySelector(".scrim .dialog");
  if (!dlg) throw new Error("scale-down confirmation dialog did not open");
  if (sent.slice(before).some((m) => m.cmd === "k8s" && m.action === "set")) {
    throw new Error("scale-down sent before confirmation");
  }
  dlg.querySelector("[data-close]").click();
  eq(sel.value, "3", "Cancel reverts select value");

  sel.value = "2";
  sel.dispatchEvent(new Event("change", { bubbles: true }));
  document.querySelector(".scrim [data-go]").click();
  const msg = sent.slice(before).find((m) => m.cmd === "k8s" && m.action === "set");
  if (!msg) throw new Error("scale-down confirm did not send k8s set");
  eq({ nodes: msg.value.nodes, force: msg.value.force }, { nodes: 2, force: true }, "confirmed scale-down payload");
  kiri.on({ type: "k8sop", op: "set", state: "done", port: 6443, want_port: 6443 });
});

t("Worker container is recognized by isKiriK8s and Stop triggers k8s stop", () => {
  eq(k8sNode()?.Id, "k8s-srv", "k8sNode stays exact for server");
  eq(isKiriK8s(serverC), true, "server matched by isKiriK8s");
  eq(isKiriK8s(worker1C), true, "labelled worker matched by isKiriK8s");
  eq(isKiriK8s({ Id: "fake", Names: ["/kiri-k8s-worker-1"], Labels: {} }), false, "unlabelled container not matched");
  eq(isKiriK8s(userC), false, "user container not matched");

  const before = sent.length;
  containerAction("stop", "k8s-w1");
  const confirm = document.querySelector(".scrim [data-go]");
  if (!confirm) throw new Error("stopping worker did not prompt Stop Kubernetes confirmation");
  confirm.click();
  const stopMsg = sent.slice(before).find((m) => m.cmd === "k8s" && m.action === "stop");
  if (!stopMsg) throw new Error("confirming worker stop did not trigger k8sDo('stop')");

  // Stopping kiri-k8s while workers exist also stops the whole cluster via k8s stop.
  k8s.op = "";
  const beforeSrv = sent.length;
  containerAction("stop", "k8s-srv");
  document.querySelector(".scrim [data-go]").click();
  if (!sent.slice(beforeSrv).some((m) => m.cmd === "k8s" && m.action === "stop")) {
    throw new Error("stopping server with live workers did not trigger k8sDo('stop')");
  }
});

t("Drifted config.nodes (1) with 3 live nodes shows 3 and confirms scale down", () => {
  kiri.on({ ...multiNodeEvt, config: { lan: false, tls_san: [], nodes: 1 } });
  prefs.tab = "kubernetes";
  show("settings");
  const sel = document.getElementById("k8s-nodes");
  eq(sel.value, "3", "selector reflects live node count despite lagging config.nodes");
  sel.value = "2";
  sel.dispatchEvent(new Event("change", { bubbles: true }));
  const dlg = document.querySelector(".scrim .dialog");
  if (!dlg) throw new Error("scale-down from drifted config did not open confirmation");
  dlg.querySelector("[data-close]").click();
  eq(sel.value, "3", "Cancel reverts to live node count");
});

t("External stopped k8s event clears stale node readiness rows", () => {
  kiri.on(multiNodeEvt);
  prefs.tab = "kubernetes";
  show("settings");
  eq(document.querySelectorAll("[data-k8snodes] .knode").length, 3, "3 nodes shown while running");
  kiri.on({ type: "k8s", state: "stopped", ready: false, context: "kiri", config: { lan: false, tls_san: [], nodes: 3 } });
  eq(document.querySelectorAll("[data-k8snodes] .knode").length, 0, "stale nodes cleared when stopped");
  eq(k8s.nodes.length, 0, "k8s.nodes state cleared");
});

report(R);
