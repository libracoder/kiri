// parity: macos windows linux
// A container is a box, a pod is that box in Kubernetes' shape, and Kubernetes
// itself (Settings, and the page that starts it) has its logo.
const R = [];
const t = (name, fn) => { try { fn(); R.push("PASS " + name); } catch (e) { R.push("FAIL " + name + ": " + e.message); } };
const d = (sel) => document.querySelector(sel + " path")?.getAttribute("d");
const icon = (sel, want, box) => {
  const got = d(sel);
  if (!got || got === "undefined") throw new Error(sel + " has no icon");
  if (got !== want) throw new Error(sel + " has another icon: " + got.slice(0, 40));
  const vb = document.querySelector(sel + " path").closest("svg").getAttribute("viewBox");
  if (vb !== box) throw new Error(sel + " is drawn on " + vb + ", not " + box);
};
const PHB = "0 0 256 256", LOGO = "0 0 24 24";
const lists = (containers) => kiri.on({ type: "lists", containers, images: [], volumes: [], networks: [] });
const pod = { ns: "default", name: "api-7d4b9", phase: "Running", ready: "1/1", restarts: 0, node: "kiri-k8s", created: "2026-11-25T10:00:00Z",
  containers: [{ name: "api", image: "app:1", state: "running", ready: true, restarts: 0 }] };
ui.vm = "running";

t("the three icons are three pictures", () => {
  if (new Set([PH.cube, PH.pods, K8S_LOGO]).size !== 3) throw new Error("two of them match");
});
t("the sidebar: Containers and Pods", () => {
  icon('nav button[data-view="containers"]', PH.cube, PHB);
  icon('nav button[data-view="pods"]', PH.pods, PHB);
});
t("a container with no logo wears the box", () => {
  lists([{ Id: "w1", Names: ["/web"], Image: "acme/web", State: "running", Status: "Up 1 hour", Created: 1, Ports: [], Labels: {} }]);
  show("containers");
  icon("#content tr.row .tile", PH.cube, PHB);
});
t("so does the page with no containers", () => {
  lists([]);
  show("containers");
  icon("#content .empty", PH.cube, PHB);
});
t("a pod wears the pod", () => {
  kiri.on({ type: "k8s", state: "running", ready: true, context: "kiri", port: 6443, pods: [pod], services: [] });
  show("pods");
  icon('#content [data-kpod="default/api-7d4b9"] .tile', PH.pods, PHB);
});
t("Kubernetes turned off shows Kubernetes' logo, not a pod", () => {
  kiri.on({ type: "k8s", state: "off", ready: false, pods: [], services: [] });
  show("pods");
  icon("#content .empty", K8S_LOGO, LOGO);
});
t("so does its entry in Settings, and its neighbours keep theirs", () => {
  prefs.tab = "kubernetes";
  show("settings");
  icon('.settings .tabs [data-stab="kubernetes"]', K8S_LOGO, LOGO);
  icon('.settings .tabs [data-stab="registries"]', PH.lock, PHB);
});
report(R);
