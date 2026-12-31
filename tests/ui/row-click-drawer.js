// parity: macos windows linux
// Consistent Table vs Split layout across all 9 list views (Containers, Compose,
// Images, Volumes, Networks, Builds, Pods, Services, Machines):
// - Table mode: full-width table, every row opens a full page (no side drawer).
// - Split mode: persistent side-by-side list + detail pane across all 9 views,
//   with Expand to full page and Back to split view.
const R = [];
const t = (name, fn) => { try { fn(); R.push("PASS " + name); } catch (e) { R.push("FAIL " + name + ": " + e.message); } };
const eq = (a, b, m) => { if (JSON.stringify(a) !== JSON.stringify(b)) throw new Error(m + ": got " + JSON.stringify(a) + " want " + JSON.stringify(b)); };

const now = Math.floor(Date.now() / 1000);
const bAt = new Date(Date.now() - 60_000).toISOString();
const bEnd = new Date(Date.now() - 30_000).toISOString();
kiri.on({
  type: "lists",
  containers: [
    { Id: "c1", Names: ["/web"], Image: "nginx:alpine", State: "running", Status: "Up 2 hours", Created: now - 7200, Ports: [{ PublicPort: 8080, PrivatePort: 80, Type: "tcp" }], Labels: {}, Mounts: [{ Type: "volume", Name: "pgdata", Destination: "/data" }], NetworkSettings: { Networks: { appnet: { IPAddress: "172.20.0.2" } } } },
    { Id: "c2", Names: ["/worker"], Image: "python:3.13", State: "exited", Status: "Exited (1) 2 minutes ago", Created: now - 3600, Ports: [], Labels: {} },
    { Id: "cmp1", Names: ["/shop-api-1"], Image: "nginx:alpine", State: "running", Status: "Up 1 hour", Created: now - 3600, Ports: [], Labels: { "com.docker.compose.project": "shop", "com.docker.compose.service": "api" } },
    { Id: "mach1", Names: ["/machine-dev"], Image: "ubuntu:24.04", State: "running", Status: "Up 10 minutes", Created: now - 600, Ports: [], Labels: { "dev.kiri.machine": "dev", "dev.kiri.machine.distro": "ubuntu", "dev.kiri.machine.home": "local" } },
  ],
  images: [
    { Id: "sha256:11111111111111111111111111111111", RepoTags: ["nginx:alpine"], Size: 60e6, Created: now - 86400 },
    { Id: "sha256:22222222222222222222222222222222", RepoTags: ["python:3.13"], Size: 180e6, Created: now - 86400 },
  ],
  volumes: [
    { Name: "pgdata", Driver: "local", Scope: "local", Mountpoint: "/var/lib/kiri/volumes/pgdata/_data", CreatedAt: "2026-11-01T00:00:00Z", Labels: { env: "dev" } },
  ],
  networks: [
    { Id: "net1", Name: "appnet", Driver: "bridge", Scope: "local", Internal: false, EnableIPv6: false, Created: "2026-11-01T00:00:00Z", IPAM: { Config: [{ Subnet: "172.20.0.0/16", Gateway: "172.20.0.1" }] }, Labels: {} },
  ],
});
kiri.on({
  type: "composeprojects",
  logos: {},
  projects: [{
    name: "shop",
    dir: "/w/shop",
    files: ["/w/shop/compose.yaml"],
    readable: true,
    services: [{ name: "api", image: "nginx:alpine", build: "", ports: [], volumes: [], depends: [], networks: ["default"], kinds: [] }],
    containers: [{ service: "api", id: "cmp1", name: "shop-api-1", image: "nginx:alpine", state: "running", status: "Up 1 hour" }],
  }],
});
kiri.on({
  type: "builds",
  builds: [{ builder: "kiri", id: "b1", name: "webapp", status: "Completed", started: bAt, completed: bEnd, steps: 4, done: 4, cached: 1 }],
});
kiri.on({
  type: "k8s",
  state: "running",
  ready: true,
  context: "kiri",
  pods: [{ ns: "default", name: "web-1", ip: "10.42.0.9", labels: { app: "web" }, status: "Running", phase: "Running", ready: "1/1", allReady: true, restarts: 0, created: "2026-10-28T00:00:00Z", containers: [{ name: "web", image: "nginx:alpine", ready: true, restarts: 0, state: "running", ports: [{ containerPort: 80, protocol: "TCP" }] }] }],
  services: [{ ns: "default", name: "web", type: "LoadBalancer", clusterIP: "10.43.42.10", ports: [{ port: 80, targetPort: 80, protocol: "TCP" }], selector: { app: "web" }, created: "2026-10-28T00:00:00Z" }],
});

const initialStripOrder = [...$("strip").children].map((el) => el.id || el.className);
show("containers");

t("Table mode starts with drawer closed and no toolbar mode toggle", () => {
  eq($("dr-pane").hidden, true, "drawer hidden");
  eq($("vmode"), null, "no toolbar toggle");
  eq(listMode(), "table", "default is table");
});

t("Table mode opens full pages with zero side drawer across all 9 list views", () => {
  const cases = [
    ["containers", '#content tbody tr.row[data-key="c1"]', "web", "#title [data-back]"],
    ["compose", '#content [data-gopen="shop"]', "shop", "#title [data-cmpback]"],
    ["images", '#content tbody tr.row[data-key="nginx:alpine"]', "nginx", "#title [data-back]"],
    ["volumes", '#content tbody tr.row[data-key="pgdata"]', "pgdata", "#title [data-back]"],
    ["networks", '#content tbody tr.row[data-key="net1"]', "appnet", "#title [data-back]"],
    ["builds", '#content tbody tr.row[data-bl="b1"]', "webapp", "#title [data-blback]"],
    ["pods", '#content tbody tr.row[data-key="default/web-1"]', "web-1", "#title [data-kback]"],
    ["services", '#content tbody tr.row[data-key="default/web"]', "web", "#title [data-kback]"],
    ["machines", '#content tbody tr.row[data-mrow="dev"]', "dev", '#title [data-m="back"]'],
  ];
  for (const [view, sel, titlePart, backSel] of cases) {
    show(view);
    eq($("dr-pane").hidden, true, `${view}: drawer hidden on table`);
    const target = document.querySelector(sel);
    if (!target) throw new Error(`${view}: missing row ${sel}`);
    target.click();
    eq($("dr-pane").hidden, true, `${view}: no side drawer in Table mode`);
    eq(ui.drawer.full, true, `${view}: full page active`);
    eq(!!$("hright").querySelector("[data-drback]"), false, `${view}: no Back to split view chip in Table mode`);
    eq($("title").textContent.includes(titlePart), true, `${view}: breadcrumb contains ${titlePart}`);
    document.querySelector(backSel).click();
    eq(!!$("content").querySelector("table"), true, `${view}: returned to full-width table`);
  }
});

t("Enter opens Volumes and Networks rows into full pages in Table mode", () => {
  show("volumes");
  ui.pick.cur = "pgdata";
  openRow(document.querySelector('#content tr[data-key="pgdata"]'));
  eq(ui.vold?.name, "pgdata", "volume opened");
  eq($("dr-pane").hidden, true, "no drawer in Table mode");
  eq(ui.drawer.full, true, "full page for volume");

  show("networks");
  openRow(document.querySelector('#content tr[data-key="net1"]'));
  eq(ui.netd?.id, "net1", "network opened");
  eq($("dr-pane").hidden, true, "no drawer in Table mode");
  eq(ui.drawer.full, true, "full page for network");
});

t("Settings Appearance shows one-time New highlight and clears it permanently", () => {
  sent.length = 0;
  kiri.on({ type: "prefs", prefs: {} });
  eq($("settings-dot").hidden, false, "settings dot visible before seen");

  show("settings");
  eq(!!document.querySelector('.settings .tabs [data-stab="appearance"] .new-pill'), true, "New pill on Appearance tab");

  document.querySelector('.settings .tabs [data-stab="appearance"]').click();
  eq(prefs.listLayoutSeen, true, "listLayoutSeen marked true");
  eq(sent.some((m) => m.type === "setpref" && m.name === "listLayoutSeen" && m.value === true), true, "setpref sent for listLayoutSeen");
  eq($("settings-dot").hidden, true, "settings dot cleared");
  eq(!!document.querySelector(".settings-body .layout-block.highlight-once"), true, "one-time highlight shown on first visit");
  eq(!!document.querySelector(".settings-body .layout-block .new-pill"), true, "New pill shown in section header on first visit");

  const block = document.querySelector(".settings-body .layout-block");
  const fontPref = Array.from(document.querySelectorAll(".settings-body .pane .pref")).find((el) => el.textContent.includes("Interface font"));
  eq(!!(block && fontPref && (block.compareDocumentPosition(fontPref) & Node.DOCUMENT_POSITION_FOLLOWING)), true, "List layout appears at top of Lists and text");

  // External credit link is a sibling button (not nested) and opens orbstack.dev without switching layout.
  const credit = document.querySelector('.settings-body .lcard [data-open-site]');
  eq(credit.closest("[data-layout-pick]"), null, "credit button is not nested inside layout button");
  sent.length = 0;
  credit.click();
  eq(sent.some((m) => m.type === "open" && m.name === "https://orbstack.dev"), true, "OrbStack external link opened");
  eq(listMode(), "table", "layout unchanged by credit link");

  // Leaving Appearance and returning never highlights again.
  document.querySelector('.settings .tabs [data-stab="general"]').click();
  eq(!!document.querySelector('.settings .tabs [data-stab="appearance"] .new-pill'), false, "New pill gone from tab");
  document.querySelector('.settings .tabs [data-stab="appearance"]').click();
  eq(!!document.querySelector(".settings-body .layout-block.highlight-once"), false, "no highlight on second visit");
  eq(!!document.querySelector(".settings-body .layout-block .new-pill"), false, "no New pill on second visit");
});

t("Split mode restores list after Settings, Expand/Back, and empty filter, and supports keyboard nav", () => {
  document.querySelector('.settings-body .lcard [data-layout-pick="split"]').click();
  eq(prefs.listLayout, "split", "pref updated to split");
  show("containers");
  eq(!!$("content").querySelector(".sp-list"), true, "split list rendered");
  eq($("dr-pane").hidden, false, "right pane always shown in split");
  eq(!!$("dr-pane").querySelector(".dr-empty"), true, "No selection shown");

  // Action buttons are outside role="option".
  eq($("content").querySelector('.sp-item button'), null, "no nested buttons inside role=option");

  // Keyboard navigation + roving tabindex + Enter activation.
  const first = $("content").querySelector('.sp-item[data-spkey="c1"]');
  first.focus();
  first.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }));
  eq(ui.detail?.id, "c1", "Enter opened c1");
  first.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true, cancelable: true }));
  eq(ui.detail?.id, "c2", "ArrowDown selected c2");
  eq($("content").querySelector('.sp-item[data-spkey="c2"]').getAttribute("aria-selected"), "true", "c2 selected");

  // Back/Forward history preserves Split pane instead of jumping to full page.
  navGo(-1);
  eq(ui.detail?.id, "c1", "back restored c1");
  eq(ui.drawer.full, false, "back stayed in split pane");
  eq($("dr-pane").hidden, false, "split pane visible after back");

  // Cmd+A in Split does not trigger hidden bulk selection.
  document.dispatchEvent(new KeyboardEvent("keydown", { key: "a", metaKey: !WIN, ctrlKey: WIN, bubbles: true, cancelable: true }));
  eq(ui.pick.keys.size, 0, "bulk select disabled in Split");

  // Leaving to Settings and returning restores .sp-list (not stale Settings DOM).
  show("settings");
  show("containers");
  eq(!!$("content").querySelector(".sp-list"), true, "split list restored after Settings");

  // Unmatched search then cleared restores .sp-list.
  ui.filter = "zzzz-no-match";
  render();
  eq(!!$("content").querySelector(".sp-list"), false, "empty state shown for unmatched filter");
  ui.filter = "";
  render();
  eq(!!$("content").querySelector(".sp-list"), true, "split list restored after clearing filter");

  // Expand then Back restores .sp-list (not stale full detail page).
  $("content").querySelector('.sp-item[data-spkey="c1"]').click();
  $("dr-pane").querySelector("[data-drexpand]").click();
  eq(ui.drawer.full, true, "expanded");
  $("hright").querySelector("[data-drback]").click();
  eq(ui.drawer.full, false, "returned from expand");
  eq(!!$("content").querySelector(".sp-list"), true, "split list DOM restored after Back to split view");
});

t("Split mode supports all 9 list views (including Compose, Builds, and Machines) with Expand and Back", () => {
  show("images");
  pullEvent({ name: "bad/image:latest", state: "done", error: "manifest unknown" });
  eq(!!$("content").querySelector('.sp-pull[data-key="pull:bad/image:latest"]'), true, "failed pull rendered in Split Images");
  ui.pulls.clear();

  const cases = [
    ["containers", "c1", ".dhead"],
    ["compose", "proj:shop", ".dhead"],
    ["compose", "ctr:cmp1", ".dhead"],
    ["images", "nginx:alpine", ".dhead"],
    ["volumes", "pgdata", ".dhead"],
    ["networks", "net1", ".dhead"],
    ["builds", ":b1", ".bl-head"],
    ["pods", "default/web-1", ".dhead"],
    ["services", "default/web", ".dhead"],
    ["machines", "dev", ".dhead"],
  ];
  for (const [view, key, headSel] of cases) {
    show(view);
    const item = $("content").querySelector(`.sp-item[data-spkey="${CSS.escape(key)}"]`);
    if (!item) throw new Error(`${view}: missing split item ${key}`);
    item.click();
    eq(!!$("dr-pane").querySelector(headSel), true, `${view} (${key}) detail rendered in split pane`);
    $("dr-pane").querySelector("[data-drexpand]").click();
    eq(ui.drawer.full, true, `${view} (${key}) expanded to full page`);
    eq($("dr-pane").hidden, true, `${view} (${key}) split pane hidden while expanded`);
    eq(!!$("hright").querySelector("[data-drback]"), true, `${view} (${key}) has Back to split view chip`);
    $("hright").querySelector("[data-drback]").click();
    eq(ui.drawer.full, false, `${view} (${key}) returned to split pane`);
    eq(!!$("content").querySelector(".sp-list"), true, `${view} (${key}) split list restored after Back`);
  }
});

t("RTL and scaled resize math clamps accurately and updates ARIA", () => {
  const ws = $("ws-split"), grip = $("ws-grip");
  show("containers");
  prefs.scale = 1.25;
  applyPrefs();
  document.documentElement.dir = "rtl";
  const rect = ws.getBoundingClientRect();
  grip.dispatchEvent(new PointerEvent("pointerdown", { clientX: rect.right - 300 * 1.25, button: 0, pointerId: 1, bubbles: true }));
  document.dispatchEvent(new PointerEvent("pointermove", { clientX: rect.right - 260 * 1.25, button: 0, pointerId: 1, bubbles: true }));
  document.dispatchEvent(new PointerEvent("pointerup", { clientX: rect.right - 260 * 1.25, button: 0, pointerId: 1, bubbles: true }));
  eq(prefs.splitLeftWidth, 260, "RTL + 125% zoom split width computed accurately");
  eq(grip.getAttribute("aria-valuenow"), "260", "grip aria-valuenow updated on drag");
  // Right-click must not initiate drag.
  grip.dispatchEvent(new PointerEvent("pointerdown", { clientX: rect.right - 200 * 1.25, button: 2, pointerId: 2, bubbles: true }));
  eq(document.body.classList.contains("dr-resizing"), false, "right-click does not start resize");
  document.documentElement.dir = "ltr";
  prefs.scale = 1;
  applyPrefs();
});

t("Split pane is a section (no OS drag/zoom) and preserves tab and req generation on re-click", () => {
  setPref("listLayout", "split");
  show("containers");
  $("content").querySelector('.sp-item[data-spkey="c1"]').click();
  const pane = $("dr-pane");
  eq(pane.tagName, "SECTION", "split pane uses section, not aside");
  sent.length = 0;
  const heading = pane.querySelector(".dhead b");
  heading.dispatchEvent(new MouseEvent("mousedown", { button: 0, bubbles: true, cancelable: true }));
  heading.dispatchEvent(new MouseEvent("dblclick", { button: 0, bubbles: true, cancelable: true }));
  eq(sent.filter((x) => x.cmd === "drag" || x.cmd === "zoom").length, 0, "pressing pane text sends no drag/zoom");

  // Switch to Logs, re-click same item: must stay on Logs without resetting.
  pane.querySelector('[data-dtab="logs"]').click();
  eq(ui.detail.tab, "logs", "on Logs tab");
  $("content").querySelector('.sp-item[data-spkey="c1"]').click();
  eq(ui.detail.tab, "logs", "re-clicking open item keeps Logs tab");

  // Returning to Overview tab tags inspect with a newer req; older req reply is ignored.
  const prevReq = ui.detail.req;
  sent.length = 0;
  pane.querySelector('[data-dtab="overview"]').click();
  const newerReq = ui.detail.req;
  eq(newerReq > prevReq, true, "Overview refresh bumps req generation");
  eq(sent.find((x) => x.cmd === "inspect")?.value, newerReq, "Overview refresh sends req value");
  kiri.on({ type: "inspect", id: "c1", req: newerReq, info: { Id: "c1", Config: { Env: ["FRESH=1"] }, State: { Running: true } } });
  kiri.on({ type: "inspect", id: "c1", req: prevReq, info: { Id: "c1", Config: { Env: ["STALE=1"] }, State: { Running: true } } });
  eq(ui.detail.info.Config.Env, ["FRESH=1"], "older req inspect reply dropped");
});

t("Escape closes topmost floating layer before clearing split selection and restores focus", () => {
  setPref("listLayout", "split");
  show("containers");
  $("content").querySelector('.sp-item[data-spkey="c1"]').click();
  eq(ui.detail?.id, "c1", "c1 selected in split pane");
  const modal = document.createElement("div");
  modal.id = "sh-modal";
  document.body.append(modal);
  document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
  eq(ui.detail?.id, "c1", "Escape with #sh-modal open does not clear selection");
  modal.remove();
  document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
  eq(ui.detail, null, "Escape clears split selection when no floating layer is open");
  eq(!!$("dr-pane").querySelector(".dr-empty"), true, "No selection shown");
  eq(document.activeElement?.dataset?.spkey, "c1", "focus returns to previously selected item");
});

t("Deleting an expanded item does not leave a stray Back chip in the list toolbar", () => {
  setPref("listLayout", "split");
  show("volumes");
  $("content").querySelector('.sp-item[data-spkey="pgdata"]').click();
  $("dr-pane").querySelector("[data-drexpand]").click();
  eq(!!$("hright").querySelector("[data-drback]"), true, "Back chip shown while expanded");
  kiri.on({ type: "lists", containers: ui.containers, images: ui.images, volumes: [], networks: ui.networks });
  eq(!!$("hright").querySelector("[data-drback]"), false, "Back chip cleared when expanded volume is deleted");
  kiri.on({ type: "lists", containers: ui.containers, images: ui.images, volumes: [{ Name: "pgdata", Driver: "local", Mountpoint: "/var/lib/kiri/volumes/pgdata", CreatedAt: "2026-01-01T00:00:00Z", Labels: {} }], networks: ui.networks });
});

t("Clicking a pod from Service details switches to Pods view cleanly", () => {
  setPref("listLayout", "split");
  show("services");
  $("content").querySelector('.sp-item[data-spkey="default/web"]').click();
  $("dr-pane").querySelector('[data-kstab="pods"]').click();
  const podBtn = $("dr-pane").querySelector('[data-kpod="default/web-1"]');
  eq(!!podBtn, true, "Service Pods tab lists matching pod");
  podBtn.click();
  eq(ui.view, "pods", "switched to pods view");
  eq(k8s.detail?.name, "web-1", "opened target pod");
  eq($("dr-pane").hidden, false, "pod rendered in split pane");
});

t("Split view docks search above the left list and colors Stop/Remove red and Start green", () => {
  const stripOrder = () => [...$("strip").children].map((el) => el.id || el.className);
  setPref("listLayout", "table");
  show("containers");
  eq(stripOrder(), initialStripOrder, "strip order intact before split search test");
  eq($("gfind").previousElementSibling?.className, "drag", "search sits right after .drag before docking");
  setPref("listLayout", "split");
  show("containers");
  eq($("sp-find-bar").hidden, false, "split search slot visible");
  eq($("gfind").parentElement, $("sp-find-bar"), "search docked in split left pane");
  const findRect = $("gfind").getBoundingClientRect();
  const listRect = $("content").getBoundingClientRect();
  eq(findRect.bottom <= listRect.top + 8, true, "search sits above the split list");
  eq(Math.abs(findRect.left - listRect.left) < 24, true, "search aligns with the split list column");

  // Typing in docked search filters the split list and preserves focus.
  const q = $("gq");
  q.focus();
  q.value = "worker";
  q.setSelectionRange(2, 4);
  q.dispatchEvent(new Event("input", { bubbles: true }));
  eq(document.activeElement, q, "search input keeps focus while filtering");
  eq($("content").querySelectorAll(".sp-item").length, 1, "filtered to matching split item");
  eq($("gfind").parentElement, $("sp-find-bar"), "search stays docked while filtering");

  // Focus and selection survive an undock/redock transition while typing.
  syncSearchDock(false);
  eq($("gfind").parentElement, $("strip"), "undocked to strip");
  eq(stripOrder(), initialStripOrder, "strip button order preserved on undock");
  eq($("gfind").previousElementSibling?.className, "drag", "search sits right after .drag on undock");
  eq(document.activeElement, q, "focus survives undock");
  eq([q.selectionStart, q.selectionEnd], [2, 4], "selection survives undock");
  syncSearchDock(true);
  eq($("gfind").parentElement, $("sp-find-bar"), "redocked to split pane");
  eq(document.activeElement, q, "focus survives redock");
  eq([q.selectionStart, q.selectionEnd], [2, 4], "selection survives redock");
  q.value = "";
  q.dispatchEvent(new Event("input", { bubbles: true }));

  // Keyboard resizing on #ws-grip has no 1px drift from .ws-left's border.
  setPref("splitLeftWidth", 300);
  render();
  const grip = $("ws-grip");
  const startW = Math.round($("ws-left").getBoundingClientRect().width);
  for (let i = 0; i < 3; i++) {
    grip.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowRight", bubbles: true, cancelable: true }));
    grip.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowLeft", bubbles: true, cancelable: true }));
  }
  eq(prefs.splitLeftWidth, startW, "Right+Left keyboard resize does not drift");

  // Stop and Remove icons resolve to --red-text and Start to --moss-text in both dark and light themes.
  const resolveToken = (varName) => {
    const probe = document.createElement("span");
    probe.style.color = `var(${varName})`;
    document.body.append(probe);
    const c = getComputedStyle(probe).color;
    probe.remove();
    return c;
  };
  const stopBtn = $("content").querySelector('.sp-row[data-key="sp:c1"] .sp-act[data-c="stop"]');
  const rmBtn = $("content").querySelector('.sp-row[data-key="sp:c1"] .sp-act[data-c="remove"]');
  const startBtn = $("content").querySelector('.sp-row[data-key="sp:c2"] .sp-act[data-c="start"]');
  eq(stopBtn?.classList.contains("halt"), true, "Stop has halt class");
  eq(rmBtn?.classList.contains("danger"), true, "Remove has danger class");
  eq(startBtn?.classList.contains("go"), true, "Start has go class");
  const prevTheme = document.documentElement.dataset.theme;
  for (const theme of ["dark", "light"]) {
    document.documentElement.dataset.theme = theme;
    const red = resolveToken("--red-text");
    const green = resolveToken("--moss-text");
    eq(getComputedStyle(stopBtn).color, red, `${theme}: Stop uses --red-text`);
    eq(getComputedStyle(rmBtn).color, red, `${theme}: Remove uses --red-text`);
    eq(getComputedStyle(startBtn).color, green, `${theme}: Start uses --moss-text`);
  }
  if (prevTheme) document.documentElement.dataset.theme = prevTheme;
  else delete document.documentElement.dataset.theme;

  // Expanding to full page, visiting Settings, or returning to Table mode restores search in original strip order.
  $("content").querySelector('.sp-item[data-spkey="c1"]').click();
  $("dr-pane").querySelector("[data-drexpand]").click();
  eq($("sp-find-bar").hidden, true, "split search slot hidden in full page");
  eq($("gfind").parentElement, $("strip"), "search returned to top strip on Expand");
  eq(stripOrder(), initialStripOrder, "strip order preserved on Expand");
  $("hright").querySelector("[data-drback]").click();
  eq($("gfind").parentElement, $("sp-find-bar"), "search re-docked on Back to split view");

  show("settings");
  eq($("sp-find-bar").hidden, true, "split search slot hidden in Settings");
  eq($("gfind").parentElement, $("strip"), "search returned to top strip in Settings");
  eq(stripOrder(), initialStripOrder, "strip order preserved in Settings");

  setPref("listLayout", "table");
  show("containers");
  eq($("sp-find-bar").hidden, true, "split search slot hidden in Table mode");
  eq($("gfind").parentElement, $("strip"), "search sits in top strip in Table mode");
  eq(stripOrder(), initialStripOrder, "strip order preserved in Table mode");
});

t("Split regressions: Compose Start/Stop & drafts, Builds rerenderScan, Machines deletion/tab/files, Expand/Back scroll & focus", () => {
  setPref("listLayout", "split");

  // 1. Compose project Stop all uses data-project and never stops unrelated containers.
  show("compose");
  const stopProj = $("content").querySelector('.sp-row[data-key="sp:proj:shop"] .sp-act[data-g="stop"]');
  eq(stopProj?.dataset.project, "shop", "Split Compose Stop all carries data-project=shop");
  sent.length = 0;
  stopProj.click();
  eq(sent.some((m) => m.type === "container" && (m.id === "c1" || m.id === "mach1")), false, "Stop all never touches unrelated containers");
  eq(sent.some((m) => m.type === "composeaction" && m.name === "shop"), true, "Stop all targets compose project shop");

  // 2. Compose re-select, switching to container and back, and Escape preserve unsaved draft.
  $("content").querySelector('.sp-item[data-spkey="proj:shop"]').click();
  kiri.on({ type: "composefile", name: "shop", path: "/w/shop/compose.yaml", hash: "h1", text: "services:\n  api:\n    image: nginx:alpine\n" });
  $("dr-pane").querySelector('[data-cmptab="file"]').click();
  cmp.draft = "services:\n  api:\n    image: nginx:1.27\n";
  // Re-clicking already selected project must not drop draft or reset tab.
  $("content").querySelector('.sp-item[data-spkey="proj:shop"]').click();
  eq(cmp.tab, "file", "re-clicking selected Compose project keeps Compose file tab");
  eq(cmp.draft.includes("nginx:1.27"), true, "re-clicking selected Compose project keeps unsaved draft");
  // Switching to child container and back restores draft when file hash matches.
  $("content").querySelector('.sp-item[data-spkey="ctr:cmp1"]').click();
  $("content").querySelector('.sp-item[data-spkey="proj:shop"]').click();
  kiri.on({ type: "composefile", name: "shop", path: "/w/shop/compose.yaml", hash: "h1", text: "services:\n  api:\n    image: nginx:alpine\n" });
  eq(cmp.draft.includes("nginx:1.27"), true, "returning to Compose project restores stashed unsaved draft");

  // Services-tab container click -> Escape also preserves draft.
  $("dr-pane").querySelector('[data-cmptab="services"]').click();
  const svcRow = $("dr-pane").querySelector('tr[data-rowopen="detail"]');
  eq(!!svcRow, true, "Services tab renders clickable container row");
  svcRow.click();
  document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
  $("content").querySelector('.sp-item[data-spkey="proj:shop"]').click();
  kiri.on({ type: "composefile", name: "shop", path: "/w/shop/compose.yaml", hash: "h1", text: "services:\n  api:\n    image: nginx:alpine\n" });
  eq(cmp.draft.includes("nginx:1.27"), true, "Services-tab container click then Escape preserves draft");

  // Compose breadcrumb ("Compose" in full-page / expanded title) also preserves draft.
  $("dr-pane").querySelector("[data-drexpand]").click();
  const cmpBack = $("title").querySelector("[data-cmpback]");
  eq(!!cmpBack, true, "Compose breadcrumb rendered in expanded title");
  cmpBack.click();
  eq(cmp.open, null, "Compose breadcrumb returns to list");
  $("content").querySelector('.sp-item[data-spkey="proj:shop"]').click();
  kiri.on({ type: "composefile", name: "shop", path: "/w/shop/compose.yaml", hash: "h1", text: "services:\n  api:\n    image: nginx:alpine\n" });
  eq(cmp.draft.includes("nginx:1.27"), true, "Compose breadcrumb preserves unsaved draft");

  // Empty draft ("") and sidebar navigation preserve unsaved edits.
  cmp.draft = "";
  show("builds");
  show("compose");
  $("content").querySelector('.sp-item[data-spkey="proj:shop"]').click();
  kiri.on({ type: "composefile", name: "shop", path: "/w/shop/compose.yaml", hash: "h1", text: "services:\n  api:\n    image: nginx:alpine\n" });
  eq(cmp.draft, "", "empty Compose draft survives sidebar navigation and reopen");
  cmp.draft = cmp.file.text;

  // 3. Builds rerenderScan keeps Split list intact instead of switching to Table.
  show("builds");
  $("content").querySelector('.sp-item[data-spkey=":b1"]').click();
  rerenderScan();
  eq(!!$("content").querySelector(".sp-list"), true, "rerenderScan keeps Split Builds list");
  eq(!!$("content").querySelector("table"), false, "rerenderScan does not replace Split list with Table");

  // 4. Machines re-select keeps active tab; Browse files keeps Split on Windows/Linux; external delete clears pane and restores full-page toolbar.
  show("machines");
  $("content").querySelector('.sp-item[data-spkey="dev"]').click();
  $("dr-pane").querySelector('[data-m="tab"][data-tab="ports"]').click();
  eq(mach.tab, "ports", "machine switched to ports tab");
  $("content").querySelector('.sp-item[data-spkey="dev"]').click();
  eq(mach.tab, "ports", "re-selecting open machine preserves ports tab");
  if (WIN || LINUX) {
    openMachine("dev", "files", { drawer: true });
    eq(ui.drawer.full, false, "Browse files stays in Split pane");
  }
  const prevCtrs = ui.containers.slice();
  kiri.on({ type: "lists", containers: ui.containers.filter((c) => c.Id !== "mach1"), images: ui.images, volumes: ui.volumes, networks: ui.networks });
  eq(mach.open, null, "externally deleted machine cleared from state");
  kiri.on({ type: "lists", containers: prevCtrs, images: ui.images, volumes: ui.volumes, networks: ui.networks });

  // External delete while Machine is open in full-page detail (Table mode) restores #hright and #ltabs.
  setPref("listLayout", "table");
  show("machines");
  openMachine("dev", "overview", { drawer: false });
  kiri.on({ type: "lists", containers: ui.containers.filter((c) => c.Id !== "mach1"), images: ui.images, volumes: ui.volumes, networks: ui.networks });
  eq(mach.open, null, "full-page deleted machine cleared");
  eq(!!$("hright").querySelector('[data-m="new"]'), true, "New machine button restored after external full-page delete");
  kiri.on({ type: "lists", containers: prevCtrs, images: ui.images, volumes: ui.volumes, networks: ui.networks });
  setPref("listLayout", "split");

  // 5. Expand and Back to split view restore scroll position and focus.
  show("containers");
  const many = Array.from({ length: 80 }, (_, idx) => ({
    Id: `bulk-${idx}`, Names: [`/svc-${idx}`], Image: "nginx:alpine", State: "running", Status: "Up 1h", Created: now - 3600, Ports: [], Labels: {},
  }));
  kiri.on({ type: "lists", containers: [...prevCtrs, ...many], images: ui.images, volumes: ui.volumes, networks: ui.networks });
  $("content").scrollTop = 600;
  const savedBefore = $("content").scrollTop;
  $("content").querySelector('.sp-item[data-spkey="bulk-40"]').click();
  $("dr-pane").querySelector("[data-drexpand]").click();
  eq(ui.drawer.full, true, "expanded from scrolled split list");
  $("hright").querySelector("[data-drback]").click();
  eq($("content").scrollTop, savedBefore, "scrollTop restored on Back to split view");
  eq(document.activeElement?.dataset?.spkey, "bulk-40", "focus restored to expanded item on Back to split view");
  kiri.on({ type: "lists", containers: prevCtrs, images: ui.images, volumes: ui.volumes, networks: ui.networks });
  setPref("listLayout", "table");
});

report(R);
