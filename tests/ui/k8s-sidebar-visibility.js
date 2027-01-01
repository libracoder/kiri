// parity: macos windows linux
// Turning Kubernetes off removes the Kubernetes section (heading, Pods, Services)
// from the sidebar; turning it on or running a cluster operation shows it.
const R = [];
const t = (name, fn) => { try { fn(); R.push("PASS " + name); } catch (e) { R.push("FAIL " + name + ": " + e.message); } };
const seen = (el) => !!el && !el.closest("[hidden]") && getComputedStyle(el).display !== "none";
const k8sVisible = () => seen($("k8s-label")) && seen($("k8s-nav"));
const k8sHidden = () => !seen($("k8s-label")) && !seen($("k8s-nav"));
const clearToasts = () => { const el = $("toasts"); if (el) el.innerHTML = ""; };
const toastsOf = (kind) => [...document.querySelectorAll(`#toasts .toast.${kind}`)];

const runningNode = () => ({ Id: "k8s1", Names: ["/kiri-k8s"], Image: "rancher/k3s:v1.37.1-k3s1", State: "running", Ports: [], Labels: { "dev.kiri.k8s": "1" }, KiriStartedAt: Date.now() / 1000 - 60 });
const stoppedNode = () => ({ ...runningNode(), State: "exited" });

t("Kubernetes sidebar group is hidden when cluster is off at startup (normal and rail)", () => {
  if (!k8sHidden()) throw new Error("expected #k8s-label and #k8s-nav hidden while Kubernetes is off");
  document.body.classList.add("rail");
  if (!k8sHidden()) throw new Error("expected #k8s-label and #k8s-nav hidden in rail mode when off");
  document.body.classList.remove("rail");
});

t("starting Kubernetes from a cached exited node stays visible when k8sop done arrives before lists", () => {
  kiri.on({ type: "state", state: "running" });
  kiri.on({ type: "lists", containers: [stoppedNode()], images: [], volumes: [], networks: [] });
  if (!k8sHidden()) throw new Error("expected hidden before start with stopped node");
  prefs.tab = "kubernetes";
  show("settings");
  const onBtn = document.querySelector('[data-k8son="1"]');
  if (!onBtn) throw new Error("missing Kubernetes On toggle in Settings");
  onBtn.click();
  if (!k8sVisible()) throw new Error("expected Kubernetes sidebar group visible while Starting");
  // Backend sends k8sop state="done" before the next lists poll refreshes the node.
  kiri.on({ type: "k8sop", op: "start", state: "done", context: "kiri", port: 6443 });
  if (!k8sVisible()) throw new Error("expected Kubernetes sidebar group to stay visible after start done even before lists");
  kiri.on({ type: "lists", containers: [runningNode()], images: [], volumes: [], networks: [] });
  kiri.on({ type: "k8s", state: "running", ready: true, context: "kiri", port: 6443, pods: [], services: [] });
  if (!k8sVisible()) throw new Error("expected Kubernetes sidebar group visible while Running");
});

t("turning Kubernetes off in Settings hides the sidebar group as soon as stop completes", () => {
  prefs.tab = "kubernetes";
  show("settings");
  const offBtn = document.querySelector('[data-k8son="0"]');
  if (!offBtn) throw new Error("missing Kubernetes Off toggle in Settings");
  offBtn.click();
  if (!k8sVisible()) throw new Error("expected Kubernetes sidebar group visible while Stopping");
  kiri.on({ type: "k8sop", op: "stop", state: "done", context: "kiri" });
  if (!k8sHidden()) throw new Error("expected Kubernetes sidebar group hidden immediately after stop completes");
  kiri.on({ type: "lists", containers: [stoppedNode()], images: [], volumes: [], networks: [] });
  if (!k8sHidden()) throw new Error("expected Kubernetes sidebar group to stay hidden when stopped container is listed");
});

t("stopping the engine (state=stopped without lists) hides the sidebar group immediately", () => {
  kiri.on({ type: "state", state: "running" });
  kiri.on({ type: "lists", containers: [runningNode()], images: [], volumes: [], networks: [] });
  kiri.on({ type: "k8s", state: "running", ready: true, context: "kiri", port: 6443, pods: [], services: [] });
  if (!k8sVisible()) throw new Error("expected visible while engine and cluster run");
  kiri.on({ type: "state", state: "stopped" });
  if (!k8sHidden()) throw new Error("expected hidden immediately when engine stops without a lists event");
  kiri.on({ type: "state", state: "running" });
});

t("failed start hides sidebar with error toast only; failed stop keeps sidebar with error toast only", () => {
  kiri.on({ type: "lists", containers: [stoppedNode()], images: [], volumes: [], networks: [] });
  clearToasts();
  k8sDo("start");
  if (!k8sVisible()) throw new Error("expected visible while start is in flight");
  kiri.on({ type: "k8sop", op: "start", state: "error", error: "boom" });
  if (!k8sHidden()) throw new Error("expected hidden after failed start");
  if (toastsOf("error").length !== 1 || toastsOf("ok").length !== 0) {
    throw new Error(`expected 1 error toast and 0 ok toasts on failed start, got err=${toastsOf("error").length} ok=${toastsOf("ok").length}`);
  }

  kiri.on({ type: "lists", containers: [runningNode()], images: [], volumes: [], networks: [] });
  clearToasts();
  k8sDo("stop");
  kiri.on({ type: "k8sop", op: "stop", state: "error", error: "boom" });
  if (!k8sVisible()) throw new Error("expected visible after failed stop of running cluster");
  if (toastsOf("error").length !== 1 || toastsOf("ok").length !== 0) {
    throw new Error(`expected 1 error toast and 0 ok toasts on failed stop, got err=${toastsOf("error").length} ok=${toastsOf("ok").length}`);
  }
});

t("external start, stop, and delete via lists updates toggle the sidebar group without delay", () => {
  kiri.on({ type: "lists", containers: [runningNode()], images: [], volumes: [], networks: [] });
  if (!k8sVisible()) throw new Error("expected Kubernetes sidebar group visible when running node arrives in lists");
  kiri.on({ type: "lists", containers: [stoppedNode()], images: [], volumes: [], networks: [] });
  if (!k8sHidden()) throw new Error("expected Kubernetes sidebar group hidden when stopped node arrives in lists");
  kiri.on({ type: "lists", containers: [runningNode()], images: [], volumes: [], networks: [] });
  kiri.on({ type: "k8s", state: "running", ready: true, context: "kiri", port: 6443, pods: [], services: [] });
  if (!k8sVisible()) throw new Error("expected Kubernetes sidebar group visible before external delete");
  kiri.on({ type: "lists", containers: [], images: [], volumes: [], networks: [] });
  if (!k8sHidden()) throw new Error("expected Kubernetes sidebar group hidden when node is removed from lists");
});

t("deleting the cluster hides the sidebar group immediately", () => {
  kiri.on({ type: "lists", containers: [runningNode()], images: [], volumes: [], networks: [] });
  kiri.on({ type: "k8s", state: "running", ready: true, context: "kiri", port: 6443, pods: [], services: [] });
  if (!k8sVisible()) throw new Error("expected Kubernetes sidebar group visible before delete");
  k8sDo("deletecluster");
  if (!k8sVisible()) throw new Error("expected Kubernetes sidebar group visible while Deleting");
  kiri.on({ type: "k8sop", op: "deletecluster", state: "done", context: "kiri" });
  if (!k8sHidden()) throw new Error("expected Kubernetes sidebar group hidden immediately after delete completes");
});

t("turning Kubernetes off hides the sidebar even if Sidebar -> Kubernetes was pinned on", () => {
  setPref("sideK8s", true);
  kiri.on({ type: "lists", containers: [runningNode()], images: [], volumes: [], networks: [] });
  kiri.on({ type: "k8s", state: "running", ready: true, context: "kiri", port: 6443, pods: [], services: [] });
  if (!k8sVisible()) throw new Error("expected visible while pinned on and running");
  k8sDo("stop");
  if (prefs.sideK8s !== null) throw new Error(`expected sideK8s reset to null on stop, got ${prefs.sideK8s}`);
  kiri.on({ type: "k8sop", op: "stop", state: "done", context: "kiri" });
  if (!k8sHidden()) throw new Error("expected Kubernetes sidebar group hidden after stop even when previously pinned on");
});

report(R);
