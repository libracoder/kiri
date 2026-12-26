// parity: macos windows linux
// Row clicks on resource lists (Containers, Images, Volumes, Networks, Pods, Services)
// open a side drawer instead of navigating away; Settings -> Appearance switches between
// Table and Split modes with a one-time "New" highlight, and Expand opens the full page.
const R = [];
const t = (name, fn) => { try { fn(); R.push("PASS " + name); } catch (e) { R.push("FAIL " + name + ": " + e.message); } };
const eq = (a, b, m) => { if (JSON.stringify(a) !== JSON.stringify(b)) throw new Error(m + ": got " + JSON.stringify(a) + " want " + JSON.stringify(b)); };

const now = Math.floor(Date.now() / 1000);
kiri.on({
  type: "lists",
  containers: [
    { Id: "c1", Names: ["/web"], Image: "nginx:alpine", State: "running", Status: "Up 2 hours", Created: now - 7200, Ports: [{ PublicPort: 8080, PrivatePort: 80, Type: "tcp" }], Labels: {}, Mounts: [{ Type: "volume", Name: "pgdata", Destination: "/data" }], NetworkSettings: { Networks: { appnet: { IPAddress: "172.20.0.2" } } } },
    { Id: "c2", Names: ["/worker"], Image: "python:3.13", State: "exited", Status: "Exited (1) 2 minutes ago", Created: now - 3600, Ports: [], Labels: {} },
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
  type: "k8s",
  state: "running",
  ready: true,
  context: "kiri",
  pods: [{ ns: "default", name: "web-1", ip: "10.42.0.9", labels: { app: "web" }, status: "Running", phase: "Running", ready: "1/1", allReady: true, restarts: 0, created: "2026-10-28T00:00:00Z", containers: [{ name: "web", image: "nginx:alpine", ready: true, restarts: 0, state: "running", ports: [{ containerPort: 80, protocol: "TCP" }] }] }],
  services: [{ ns: "default", name: "web", type: "LoadBalancer", clusterIP: "10.43.42.10", ports: [{ port: 80, targetPort: 80, protocol: "TCP" }], selector: { app: "web" }, created: "2026-10-28T00:00:00Z" }],
});

show("containers");

t("Table mode starts with drawer closed and no toolbar mode toggle", () => {
  eq($("dr-pane").hidden, true, "drawer hidden");
  eq($("vmode"), null, "no toolbar toggle");
  eq(listMode(), "table", "default is table");
});

t("Clicking a container row opens the drawer without leaving the list", () => {
  const row = document.querySelector('#content tbody tr.row[data-key="c1"]');
  row.click();
  eq($("dr-pane").hidden, false, "drawer visible");
  eq(ui.drawer.full, false, "not full page");
  eq($("title").textContent, "Containers", "title stays Containers");
  eq(row.classList.contains("inspected"), true, "row highlighted");
  eq(!!$("dr-pane").querySelector(".dhead"), true, "drawer renders container detail");
});

t("Back/Forward history preserves drawer mode instead of jumping to full page", () => {
  document.querySelector('#content tbody tr.row[data-key="c2"]').click();
  eq(ui.detail?.id, "c2", "switched to c2 in drawer");
  navGo(-1);
  eq(ui.detail?.id, "c1", "back restored c1");
  eq(ui.drawer.full, false, "back stayed in drawer");
  eq($("dr-pane").hidden, false, "drawer visible after back");
});

t("Escape closes only the topmost layer (menu/dialog/picks before drawer)", () => {
  const scrim = document.createElement("div");
  scrim.className = "scrim";
  document.body.append(scrim);
  document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }));
  eq(!!document.querySelector(".scrim"), false, "first Escape closed dialog");
  eq($("dr-pane").hidden, false, "drawer stayed open after closing dialog");

  ui.pick.keys.add("c1");
  document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }));
  eq(ui.pick.keys.size, 0, "Escape cleared row picks");
  eq($("dr-pane").hidden, false, "drawer stayed open after clearing picks");

  document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }));
  eq($("dr-pane").hidden, true, "next Escape closed drawer");
});

t("Expand opens full-page detail and Back to drawer returns to drawer", () => {
  document.querySelector('#content tbody tr.row[data-key="c1"]').click();
  $("dr-pane").querySelector("[data-drexpand]").click();
  eq(ui.drawer.full, true, "full page active");
  eq($("dr-pane").hidden, true, "drawer hidden in full page");
  eq(!!$("hright").querySelector("[data-drback]"), true, "Back to drawer button shown");
  $("hright").querySelector("[data-drback]").click();
  eq(ui.drawer.full, false, "returned to drawer");
  eq($("dr-pane").hidden, false, "drawer visible again");
  $("dr-pane").querySelector("[data-drclose]").click();
  eq($("dr-pane").hidden, true, "drawer closed");
});

t("Table drawer hides the right columns and keeps Image pulls ticking", () => {
  show("images");
  document.querySelector('#content tbody tr.row[data-key="nginx:alpine"]').click();
  const visCols = [...document.querySelectorAll('#content table[data-view="images"] thead th')].filter((th) => !th.classList.contains("dr-hide") && !th.classList.contains("ck")).map((th) => th.dataset.sort || th.textContent.trim());
  eq(visCols.includes("repo"), true, "Repository visible");
  eq(visCols.includes("tag"), true, "Tag visible");
  eq(visCols.includes("created"), false, "Created hidden");
  eq(visCols.includes("pulled"), false, "Pulled hidden");

  pullEvent({ name: "alpine:latest", state: "progress", got: 50, total: 100 });
  pullEvent({ name: "alpine:latest", state: "progress", got: 90, total: 100 });
  const bar = document.querySelector('#content [data-pcell="alpine:latest"] .pbar span');
  eq(bar?.style.width, "90%", "pull progress updates while image drawer is open");
  ui.pulls.clear();

  show("pods");
  document.querySelector('#content tbody tr.row[data-key="default/web-1"]').click();
  const podCols = [...document.querySelectorAll('#content table[data-view="pods"] thead th')].filter((th) => !th.classList.contains("dr-hide") && !th.classList.contains("ck")).map((th) => th.dataset.sort || th.textContent.trim());
  eq(podCols.includes("status"), true, "Pod Status stays visible");
  // Leaving Pods clears k8s.detail so returning never pops up full page.
  show("containers");
  show("pods");
  eq(k8s.detail, null, "pod detail cleared when leaving view");
  eq($("dr-pane").hidden, true, "drawer stays closed on return");
});

t("Enter opens Volumes and Networks rows in Table mode", () => {
  show("volumes");
  ui.pick.cur = "pgdata";
  openRow(document.querySelector('#content tr[data-key="pgdata"]'));
  eq(ui.vold?.name, "pgdata", "volume opened");
  eq($("dr-pane").hidden, false, "volume drawer open");
  show("networks");
  openRow(document.querySelector('#content tr[data-key="net1"]'));
  eq(ui.netd?.id, "net1", "network opened");
  eq($("dr-pane").hidden, false, "network drawer open");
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
  const themePref = Array.from(document.querySelectorAll(".settings-body .pane > .pref")).find((el) => el.textContent.includes("Theme"));
  eq(!!(block && themePref && (block.compareDocumentPosition(themePref) & Node.DOCUMENT_POSITION_FOLLOWING)), true, "List layout appears before Theme");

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

t("Split Images renders active/failed pulls and all six views support split + Expand/Back", () => {
  show("images");
  pullEvent({ name: "bad/image:latest", state: "done", error: "manifest unknown" });
  eq(!!$("content").querySelector('.sp-pull[data-key="pull:bad/image:latest"]'), true, "failed pull rendered in Split Images");
  ui.pulls.clear();

  for (const [view, key] of [["volumes", "pgdata"], ["networks", "net1"], ["images", "nginx:alpine"], ["pods", "default/web-1"], ["services", "default/web"]]) {
    show(view);
    $("content").querySelector(`.sp-item[data-spkey="${key}"]`).click();
    eq(!!$("dr-pane").querySelector(".dhead"), true, view + " detail rendered in split pane");
    $("dr-pane").querySelector("[data-drexpand]").click();
    eq(ui.drawer.full, true, view + " expanded to full page");
    eq(!!$("hright").querySelector("[data-drback]"), true, view + " has back chip");
    $("hright").querySelector("[data-drback]").click();
    eq(ui.drawer.full, false, view + " returned to split pane");
    eq(!!$("content").querySelector(".sp-list"), true, view + " split list restored after Back");
  }
});

t("RTL and scaled resize math clamps accurately", () => {
  const ws = $("ws-split"), grip = $("ws-grip");
  show("containers");
  prefs.scale = 1.25;
  applyPrefs();
  document.documentElement.dir = "rtl";
  const rect = ws.getBoundingClientRect();
  grip.dispatchEvent(new PointerEvent("pointerdown", { clientX: rect.right - 300 * 1.25, pointerId: 1, bubbles: true }));
  grip.dispatchEvent(new PointerEvent("pointermove", { clientX: rect.right - 260 * 1.25, pointerId: 1, bubbles: true }));
  grip.dispatchEvent(new PointerEvent("pointerup", { clientX: rect.right - 260 * 1.25, pointerId: 1, bubbles: true }));
  eq(prefs.splitLeftWidth, 260, "RTL + 125% zoom split width computed accurately");
  document.documentElement.dir = "ltr";
  prefs.scale = 1;
  applyPrefs();
});

t("Builds keeps its native split layout without drawer pane", () => {
  show("builds");
  eq($("dr-pane").hidden, true, "drawer pane hidden on Builds");
});

report(R);
