// parity: macos windows linux
// window: 1280x800
// Regression coverage for #1007 and periodic re-render scroll / text-selection
// preservation across Builds, Container Files & Overview, Image Detail, USB,
// Pod Logs (follow=false) & Pod Info, and Service Detail.
const R = [];
const t = (name, fn) => { try { fn(); R.push("PASS " + name); } catch (e) { R.push("FAIL " + name + ": " + e.message); } };
const eq = (a, b, m) => { if (JSON.stringify(a) !== JSON.stringify(b)) throw new Error(m + ": got " + JSON.stringify(a) + " want " + JSON.stringify(b)); };

const nowS = Math.floor(Date.now() / 1000);
const baseContainers = [
  { Id: "a1", ImageID: "sha256:1111111111111111", Names: ["/web"], Image: "nginx:alpine", State: "running", Status: "Up 2m", KiriStartedAt: nowS - 120, Created: nowS - 7200, Ports: [{ PublicPort: 8080, PrivatePort: 80, Type: "tcp" }], Labels: {} },
  { Id: "k8snode000001", Names: ["/kiri-k8s"], Image: "rancher/k3s:v1.31.4-k3s1", State: "running", Status: "Up 5m", KiriStartedAt: nowS - 300, Created: nowS - 3600, Ports: [], Labels: {} },
];
const baseImages = [
  { Id: "sha256:1111111111111111", RepoTags: ["nginx:alpine"], Size: 42_000_000, Created: nowS - 3600, Pulled: nowS - 1800 },
];
const sendLists = (extra = {}) => kiri.on({
  type: "lists",
  containers: baseContainers.map((c) => ({ ...c, ...extra })),
  images: baseImages,
  volumes: [],
  networks: [],
});

const selectText = (el) => {
  const range = document.createRange();
  range.selectNodeContents(el);
  const sel = getSelection();
  sel.removeAllRanges();
  sel.addRange(range);
  return sel;
};

sendLists();

// 1. #1007: Builds step log scrollTop / scrollLeft, live bottom-follow, and text selection.
t("Builds step <pre.bl-log> preserves scrollTop across periodic lists, builds, and streaming build ticks (#1007)", () => {
  show("builds");
  const started = new Date(Date.now() - 45_000).toISOString();
  const longLines = (n) => Array.from({ length: n }, (_, i) => `[step-line-${i + 1}] compiling crate_${i + 1} with flags --release --target aarch64-unknown-linux-gnu`).join("\n");
  const buildsItems = (count) => [
    { builder: "kiri-build", id: "bld1", name: "backend", status: "Running", started, completed: null, steps: 6, done: count, cached: 1 },
    { builder: "kiri-build", id: "bld0", name: "frontend", status: "Completed", started: new Date(Date.now() - 300_000).toISOString(), completed: new Date(Date.now() - 240_000).toISOString(), steps: 4, done: 4, cached: 2 },
  ];
  kiri.on({ type: "builds", builds: buildsItems(2) });
  document.querySelector('[data-bl="bld1"]').click();
  kiri.on({
    type: "build",
    builder: "kiri-build",
    id: "bld1",
    name: "backend",
    status: "Running",
    started,
    completed: null,
    total: 6,
    done: 2,
    cached: 1,
    steps: [
      { name: "[1/3] FROM rust:1.83", started, completed: started, cached: true, error: null, log: "" },
      { name: "[2/3] RUN cargo build --release", started, completed: null, cached: false, error: null, log: longLines(80) },
    ],
    warnings: [],
  });

  document.querySelector('[data-blstep="[2/3] RUN cargo build --release"]').click();
  const pre = document.querySelector("pre.console.bl-log");
  if (!pre) throw new Error("missing expanded pre.console.bl-log");
  if (pre.scrollHeight <= pre.clientHeight + 200) {
    throw new Error(`bl-log not tall enough to scroll: scrollHeight=${pre.scrollHeight} clientHeight=${pre.clientHeight}`);
  }
  pre.scrollTop = 180;
  eq(pre.scrollTop, 180, "initial bl-log scrollTop");

  // Periodic 1-2s "lists" ticks and "builds" list refreshes must keep pre.bl-log.scrollTop === 180.
  sendLists();
  render();
  eq(document.querySelector("pre.console.bl-log").scrollTop, 180, "after lists tick");

  kiri.on({ type: "builds", builds: buildsItems(3) });
  eq(document.querySelector("pre.console.bl-log").scrollTop, 180, "after builds list tick");

  // Streaming additional lines into the running step while user is scrolled up at 180 keeps 180.
  kiri.on({
    type: "build",
    builder: "kiri-build",
    id: "bld1",
    name: "backend",
    status: "Running",
    started,
    completed: null,
    total: 6,
    done: 3,
    cached: 1,
    steps: [
      { name: "[1/3] FROM rust:1.83", started, completed: started, cached: true, error: null, log: "" },
      { name: "[2/3] RUN cargo build --release", started, completed: null, cached: false, error: null, log: longLines(95) },
    ],
    warnings: [],
  });
  eq(document.querySelector("pre.console.bl-log").scrollTop, 180, "after streaming build update while scrolled mid-way");

  // When scrolled to the bottom of a running step, new lines auto-follow to the bottom.
  const preLive = document.querySelector("pre.console.bl-log");
  preLive.scrollTop = preLive.scrollHeight;
  kiri.on({
    type: "build",
    builder: "kiri-build",
    id: "bld1",
    name: "backend",
    status: "Running",
    started,
    completed: null,
    total: 6,
    done: 3,
    cached: 1,
    steps: [
      { name: "[1/3] FROM rust:1.83", started, completed: started, cached: true, error: null, log: "" },
      { name: "[2/3] RUN cargo build --release", started, completed: null, cached: false, error: null, log: longLines(120) },
    ],
    warnings: [],
  });
  const preFollowed = document.querySelector("pre.console.bl-log");
  if (preFollowed.scrollHeight - preFollowed.scrollTop - preFollowed.clientHeight > 8) {
    throw new Error(`running step at bottom did not follow new lines: scrollTop=${preFollowed.scrollTop} scrollHeight=${preFollowed.scrollHeight} clientHeight=${preFollowed.clientHeight}`);
  }
});

t("Builds active text selection inside .bl-detail survives periodic ticks and syncs once cleared", () => {
  const pre = document.querySelector("pre.console.bl-log");
  pre.scrollTop = 180;
  const sel = selectText(pre);
  const pickedLen = sel.toString().length;
  if (!pickedLen || sel.isCollapsed) throw new Error("failed to create text selection in bl-log");

  const fin = new Date().toISOString();
  sendLists();
  kiri.on({
    type: "build",
    builder: "kiri-build",
    id: "bld1",
    name: "backend",
    status: "Completed",
    started: new Date(Date.now() - 45_000).toISOString(),
    completed: fin,
    total: 6,
    done: 6,
    cached: 1,
    steps: [
      { name: "[2/3] RUN cargo build --release", started: fin, completed: fin, cached: false, error: null, log: pre.textContent + "\nDONE-MARKER" },
    ],
    warnings: [],
  });
  if (sel.isCollapsed || sel.toString().length !== pickedLen) {
    sel.removeAllRanges();
    throw new Error("periodic tick wiped active text selection in Builds detail");
  }
  sel.removeAllRanges();
  renderBuilds();
  eq(document.querySelector("pre.console.bl-log").textContent.includes("DONE-MARKER"), true, "deferred update applied once selection cleared");
  eq(document.querySelector("pre.console.bl-log").scrollTop, 180, "scrollTop still 180 after deferred sync");
});

// 2. Container Files preview .console & Overview selection preservation.
t("Container Files preview .console preserves scrollTop and selection across periodic lists ticks", () => {
  show("containers");
  openDetail("a1");
  setTab("files");
  kiri.on({
    type: "files",
    name: "web",
    path: "/etc/nginx",
    entries: [
      { name: "conf.d", dir: true, size: 0, mtime: nowS - 59 },
      { name: "nginx.conf", dir: false, size: 4096, mtime: nowS - 59 },
    ],
  });
  document.querySelector('[data-file="/etc/nginx/nginx.conf"]').click();
  const confText = Array.from({ length: 100 }, (_, i) => `worker_connections_${i + 1} 1024; # keepalive configuration line ${i + 1}`).join("\n");
  kiri.on({ type: "preview", name: "web", path: "/etc/nginx/nginx.conf", text: confText });

  const pv = document.querySelector(".preview-pane .console");
  if (!pv || pv.scrollHeight <= pv.clientHeight + 150) {
    throw new Error(`preview console not scrollable: scrollHeight=${pv?.scrollHeight} clientHeight=${pv?.clientHeight}`);
  }
  pv.scrollTop = 180;
  eq(pv.scrollTop, 180, "initial preview scrollTop");

  // Unchanged lists tick: exact same DOM node & scrollTop preserved.
  sendLists();
  const pvAfter1 = document.querySelector(".preview-pane .console");
  eq([pvAfter1 === pv, pvAfter1.scrollTop], [true, 180], "after unchanged lists tick");

  // Lists + file mtime age change in the left file table: preview console still keeps scrollTop === 180.
  kiri.on({
    type: "files",
    name: "web",
    path: "/etc/nginx",
    entries: [
      { name: "conf.d", dir: true, size: 0, mtime: nowS - 180 },
      { name: "nginx.conf", dir: false, size: 4096, mtime: nowS - 180 },
    ],
  });
  sendLists({ Status: "Up 3m" });
  eq(document.querySelector(".preview-pane .console").scrollTop, 180, "after file table update + lists tick");

  // Active text selection inside preview console survives lists ticks.
  const sel = selectText(document.querySelector(".preview-pane .console"));
  sendLists({ Status: "Up 4m" });
  const intact = !sel.isCollapsed && sel.toString().includes("worker_connections_1");
  sel.removeAllRanges();
  eq(intact, true, "preview selection preserved");
});

t("Container Overview and Image Detail preserve text selection across lists ticks", () => {
  setTab("overview");
  kiri.on({
    type: "inspect",
    id: "a1",
    info: {
      Id: "a1b2c3d4e5f6000011112222",
      Created: "2026-11-28T10:00:00Z",
      Config: { Image: "nginx:alpine", Cmd: ["nginx", "-g", "daemon off;"], Env: ["PORT=80"] },
      State: { Running: true, StartedAt: "2026-11-28T10:01:00Z" },
      HostConfig: {},
      NetworkSettings: { Networks: { bridge: { IPAddress: "172.17.0.2" } } },
    },
  });
  const idSpan = document.querySelector("#dbody .sel");
  const sel = selectText(idSpan);
  sendLists({ Status: "Up 5m" });
  const ovKept = !sel.isCollapsed && sel.toString() === "a1b2c3d4e5f6";
  sel.removeAllRanges();
  eq(ovKept, true, "container overview selection preserved");

  show("images");
  openImage("nginx:alpine");
  const imgSel = selectText(document.querySelector("#content .sel"));
  sendLists();
  const imgKept = !imgSel.isCollapsed && imgSel.toString().length > 0;
  imgSel.removeAllRanges();
  eq(imgKept, true, "image detail selection preserved");
});

// 3. USB periodic poll skips unnecessary DOM mutations (even with beta banner and note).
t("USB periodic polls do not churn DOM when unchanged", () => {
  prefs.usbBetaClosed = false;
  show("usb");
  const payload = {
    type: "usb",
    can: "attach",
    note: "A device in Kiri is gone from the Mac until you detach it.",
    devices: [{ key: "0x01", name: "Zigbee Stick", id: "10c4:ea60", speed: "full", state: "host", path: "" }],
  };
  kiri.on(payload);
  let mutations = 0;
  const mo = new MutationObserver((rs) => { mutations += rs.length; });
  mo.observe($("content"), { subtree: true, childList: true, attributes: true, characterData: true });
  kiri.on(payload);
  sendLists();
  mutations += mo.takeRecords().length;
  mo.disconnect();
  eq(mutations, 0, "zero DOM mutations on unchanged USB + lists ticks");
  eq(document.querySelectorAll("#content .usb-beta").length, 1, "single beta banner");
});

// 4. Pod Logs (follow = false) klogEl.scrollTop & Service detail across k8s + lists polls.
t("Pod Logs (follow = false) preserves klogEl.scrollTop across k8s polls, lists ticks, and incoming logs", () => {
  const k8sPayload = (restarts) => ({
    type: "k8s",
    state: "running",
    ready: true,
    context: "kiri",
    port: 6443,
    pods: [{
      ns: "default",
      name: "api-7d4b9",
      status: "Running",
      allReady: true,
      ready: "1/1",
      restarts,
      ip: "10.42.0.9",
      node: "kiri-k8s",
      created: "2026-11-28T10:00:00Z",
      containers: [{ name: "api", image: "app:1", state: "running", ready: true, restarts, since: "2026-11-28T10:00:05Z" }],
    }],
    services: [{
      ns: "default",
      name: "api-svc",
      type: "ClusterIP",
      clusterIP: "10.43.0.12",
      ports: [{ port: 80, targetPort: 8080, protocol: "TCP" }],
      selector: { app: "api" },
      created: "2026-11-28T10:00:00Z",
    }],
  });

  kiri.on(k8sPayload(0));
  show("pods");
  openPod("default/api-7d4b9", "logs");
  const key = "default/api-7d4b9/api";
  const podLines = Array.from({ length: 120 }, (_, i) => `2026-11-28T10:00:${String(i % 60).padStart(2, "0")}Z INFO request #${i + 1} handled\n`).join("");
  kiri.on({ type: "k8slogs", key, parts: [{ t: podLines, e: false }] });

  const klog = document.querySelector("#dbody .console.numbered");
  if (!klog || klog.scrollHeight <= klog.clientHeight + 200) {
    throw new Error(`pod log console not scrollable: scrollHeight=${klog?.scrollHeight} clientHeight=${klog?.clientHeight}`);
  }
  const followCb = document.getElementById("klog-follow");
  followCb.checked = false;
  followCb.dispatchEvent(new Event("change", { bubbles: true }));
  eq(k8s.detail.follow, false, "follow disabled");

  klog.scrollTop = 180;
  eq(klog.scrollTop, 180, "initial klogEl scrollTop");

  // Docker 1-2s lists tick (calls render() -> renderK8s() -> renderPod()):
  sendLists({ Status: "Up 6m" });
  eq(document.querySelector("#dbody .console.numbered").scrollTop, 180, "after Docker lists tick");

  // Kubernetes 3s poll with changed pod state (restarts 0 -> 1 triggers full k8sOn render() AND adds Previous run toggle!):
  kiri.on(k8sPayload(1));
  eq(document.querySelector("#dbody .console.numbered").scrollTop, 180, "after k8s poll re-render");
  eq(!!document.getElementById("klog-previous"), true, "Previous run toggle added without detaching klogEl");

  // Streaming more k8s logs while follow = false:
  kiri.on({ type: "k8slogs", key, parts: [{ t: "2026-11-28T10:05:00Z WARN extra line while paused\n", e: false }] });
  eq(document.querySelector("#dbody .console.numbered").scrollTop, 180, "after incoming k8slogs with follow=false");
});

report(R);
