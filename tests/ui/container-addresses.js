// parity: macos windows linux
// Settings -> Network -> Container addresses: the pool new networks take their
// subnets from, on every system. The line under it checks it as it's typed:
// red for a range Kiri can't use, amber when it overlaps one of this
// computer's networks, green with the room it has. Back to the default is a
// link; Save sends the pool with the proxy settings, and a red one can't be saved.
const R = [];
const t = (name, fn) => { try { fn(); R.push("PASS " + name); } catch (e) { R.push("FAIL " + name + ": " + e.message); } };
const eq = (a, b, m) => { if (JSON.stringify(a) !== JSON.stringify(b)) throw new Error(m + ": got " + JSON.stringify(a) + " want " + JSON.stringify(b)); };
const proxyEvent = (pool = "172.16.0.0/12", bridge = "172.17.0.0/16", extra = {}) => ({ type: "proxy",
  settings: { mode: "system", http: "", https: "", no_proxy: "", containers: false },
  effective: { http: null, https: null, no_proxy: [], pac: false },
  pool: { pool, default: "172.16.0.0/12", bridge, host: [{ name: "VPN (utun4)", net: "172.20.0.0/16" }, { name: "Wi-Fi (en0)", net: "192.168.1.0/24" }] },
  ...extra });
const proxySaved = (saved, pool = "172.16.0.0/12", bridge = "172.17.0.0/16", extra = {}) => proxyEvent(pool, bridge, { saved, ...extra });
const network = () => { prefs.tab = "network"; show("settings"); };
const field = () => document.getElementById("px-pool");
const hint = () => document.getElementById("pool-hint");
const save = () => document.querySelector("#content [data-savepx]");
const put = (v) => { const f = field(); f.value = v; f.dispatchEvent(new Event("input", { bubbles: true })); };
const items = [];

kiri.on(proxyEvent());
network();
for (const r of document.querySelectorAll("#content .pref .t")) items.push(`network row ${r.textContent.trim()}`);
if (field()) items.push("network container addresses field");

t("the row shows the pool in a mono field after Pass to containers", () => {
  const rows = [...document.querySelectorAll("#content .pref .t")].map((r) => r.textContent.trim());
  eq(rows.slice(-2), ["Pass to containers", "Container addresses"], "rows");
  eq(field().value, "172.16.0.0/12", "value");
  if (!/IP range for new container networks/.test(document.querySelector("#content .pane").textContent)) throw new Error("no description");
  if (!/VPNs need no extra setup/.test(document.querySelector("#content .res-foot").textContent)) throw new Error("footer: " + document.querySelector("#content .res-foot").textContent);
});
t("the default that overlaps a VPN is amber and names it, with no reset link", () => {
  eq(hint().className, "pool-hint warn", "class");
  if (!hint().textContent.includes("Overlaps VPN (utun4) (172.20.0.0/16). New networks will skip those addresses.")) throw new Error(hint().textContent);
  if (hint().querySelector("[data-poolreset]")) throw new Error("reset link on the default");
  if (save().disabled) throw new Error("Save blocked on amber");
});
t("a free range is green, with the room it has and a reset link", () => {
  put("10.200.0.0/16");
  eq(hint().className, "pool-hint ok", "class");
  if (!hint().textContent.includes("No conflicts with your local networks. Up to 256 /24 networks.")) throw new Error(hint().textContent);
  if (!hint().textContent.includes("Existing networks keep their addresses.")) throw new Error("no note on existing networks");
  if (!hint().textContent.includes("The default network moves on next restart.")) throw new Error("no note on the default bridge");
  if (!hint().querySelector("[data-poolreset]")) throw new Error("no reset link");
  eq(hint().querySelector("[data-poolreset]").textContent.trim(), "Reset to 172.16.0.0/12", "reset label");
  put("10.0.0.0/8");
  if (!hint().textContent.includes("Up to 256 /16 networks.")) throw new Error(hint().textContent);
  put("192.168.5.0/24");
  if (!hint().textContent.includes("Up to 1 /24 network.")) throw new Error(hint().textContent);
});
t("a range over Wi-Fi is amber", () => {
  put("192.168.0.0/16");
  eq(hint().className, "pool-hint warn", "class");
  if (!hint().textContent.includes("Overlaps Wi-Fi (en0) (192.168.1.0/24). New networks will skip those addresses.")) throw new Error(hint().textContent);
});
t("a range Kiri can't use is red and blocks Save", () => {
  for (const bad of ["10.200.0.0", "10.200.0.0/25", "10.0.0.0/7", "300.1.0.0/16", "010.200.0.0/16", "10.200.0.0/08", "nonsense"]) {
    put(bad);
    eq(hint().className, "pool-hint err", bad);
    if (!hint().textContent.includes("Enter a CIDR range from /8 to /24, such as 10.200.0.0/16.")) throw new Error(bad + ": " + hint().textContent);
    if (!field().classList.contains("bad")) throw new Error(bad + ": field not marked");
    if (!save().disabled) throw new Error(bad + ": Save enabled");
  }
  put("8.8.0.0/16");
  eq(hint().className, "pool-hint err", "public range");
  if (!hint().textContent.includes("Must be a private range (10.0.0.0/8, 172.16.0.0/12, or 192.168.0.0/16).")) throw new Error(hint().textContent);
  sent.length = 0;
  save().click();
  document.dispatchEvent(new MouseEvent("click", { bubbles: true }));
  eq(sent.filter((m) => m.type === "setproxy").length, 0, "setproxy sent");
});
t("Back to the default puts it back", () => {
  put("10.200.0.0/16");
  hint().querySelector("[data-poolreset]").click();
  eq(field().value, "172.16.0.0/12", "value");
  eq(ui.pxDraft.pool, "172.16.0.0/12", "draft");
  eq(hint().className, "pool-hint warn", "class");
  if (hint().querySelector("[data-poolreset]")) throw new Error("reset link still there");
});
t("host IP in the same range normalizes for notes and Reset link", () => {
  put("172.16.0.1/12");
  eq(hint().className, "pool-hint warn", "class");
  if (!hint().textContent.includes("Normalizes to 172.16.0.0/12 (default).")) throw new Error("missing default normalization hint: " + hint().textContent);
  if (/Existing networks keep their addresses/.test(hint().textContent)) throw new Error("false existing-networks note: " + hint().textContent);
  if (hint().querySelector("[data-poolreset]")) throw new Error("false reset link on normalized default");
});
t("unaligned CIDRs clarify their normalized range for both default and custom pools", () => {
  put("172.18.0.0/12");
  eq(hint().className, "pool-hint warn", "default-normalized class");
  if (!hint().textContent.includes("Normalizes to 172.16.0.0/12 (default).")) throw new Error("172.18.0.0/12 hint: " + hint().textContent);
  if (hint().querySelector("[data-poolreset]")) throw new Error("false reset link for 172.18.0.0/12");

  put("10.200.7.9/16");
  eq(hint().className, "pool-hint ok", "custom-normalized class");
  if (!hint().textContent.includes("Normalizes to 10.200.0.0/16.")) throw new Error("10.200.7.9/16 hint: " + hint().textContent);
  if (hint().textContent.includes("(default)")) throw new Error("unexpected (default) on custom pool: " + hint().textContent);
  if (!hint().querySelector("[data-poolreset]")) throw new Error("missing reset link for 10.200.7.9/16");

  put("10.200.0.0/16");
  if (/Normalizes to/.test(hint().textContent)) throw new Error("aligned CIDR should not show normalization note: " + hint().textContent);
});
t("late proxy refresh preserves an edited pool and proxy-only Save omits pool", () => {
  put("10.200.0.0/16");
  kiri.on(proxyEvent());
  eq(field().value, "10.200.0.0/16", "dirty pool kept after refresh");
  // Saving after a clean proxy event without touching pool omits `pool` so CLI changes aren't overwritten.
  ui.pxPoolDirty = false;
  kiri.on(proxyEvent());
  sent.length = 0;
  save().click();
  const m = sent.find((x) => x.type === "setproxy");
  if (!m || "pool" in m.value) throw new Error("proxy-only save sent pool: " + JSON.stringify(m));
  kiri.on(proxySaved(true));
});
t("Save sends the pool with the proxy settings", () => {
  put("10.200.0.0/16");
  if (save().disabled) throw new Error("Save blocked");
  sent.length = 0;
  save().click();
  const m = sent.find((x) => x.type === "setproxy");
  if (!m) throw new Error("sent " + JSON.stringify(sent));
  eq([m.value.pool, m.value.mode], ["10.200.0.0/16", "system"], "value");
});
t("once saved and the bridge has moved, no notes and the reset link stays", () => {
  kiri.on(proxySaved(true, "10.200.0.0/16", "10.200.0.0/24"));
  network();
  eq(field().value, "10.200.0.0/16", "value");
  eq(ui.pxPoolDirty, false, "dirty cleared on saved:true");
  eq(ui.pxSaving, false, "saving cleared on saved:true");
  eq(hint().className, "pool-hint ok", "class");
  if (/keep their addresses|next restart/.test(hint().textContent)) throw new Error(hint().textContent);
  if (!hint().querySelector("[data-poolreset]")) throw new Error("no reset link");
});
t("concurrent proxy read during save keeps unsaved draft and dirty flag until saved reply arrives", () => {
  kiri.on(proxyEvent("172.16.0.0/12", "172.17.0.0/16"));
  network();
  put("10.201.7.5/16");
  sent.length = 0;
  save().click();
  eq(ui.pxSaving, true, "saving in flight");
  eq(ui.pxPoolDirty, true, "dirty while saving");

  // A concurrent proxy read (no `saved` key) arrives before the save finishes.
  kiri.on(proxyEvent("172.16.0.0/12", "172.17.0.0/16"));
  eq(field().value, "10.201.7.5/16", "draft preserved across concurrent read");
  eq(ui.pxPoolDirty, true, "dirty preserved across concurrent read");
  eq(ui.pxSaving, true, "saving still in flight across concurrent read");

  // Now the save reply arrives with the daemon's normalized CIDR.
  kiri.on(proxySaved(true, "10.201.0.0/16", "10.201.0.0/24"));
  eq(field().value, "10.201.0.0/16", "normalized saved pool adopted");
  eq(ui.pxPoolDirty, false, "dirty cleared after saved:true");
  eq(ui.pxSaving, false, "saving cleared after saved:true");
});
t("failed save preserves unsaved pool and custom proxy draft for retry", () => {
  kiri.on(proxyEvent("172.16.0.0/12", "172.17.0.0/16"));
  network();
  document.querySelector('#content [data-pxmode="custom"]').click();
  const http = document.getElementById("px-http");
  http.value = "http://proxy.corp:3128";
  http.dispatchEvent(new Event("input", { bubbles: true }));
  put("10.202.0.0/16");
  sent.length = 0;
  save().click();

  // Save fails (`saved: false`): drafts and dirty flags stay intact.
  kiri.on(proxySaved(false, "172.16.0.0/12", "172.17.0.0/16"));
  eq(field().value, "10.202.0.0/16", "pool draft kept on failed save");
  eq(document.getElementById("px-http")?.value, "http://proxy.corp:3128", "custom proxy draft kept on failed save");
  eq(ui.pxPoolDirty, true, "dirty kept on failed save");
  eq(ui.pxSaving, false, "saving cleared on failed save");

  // Daemon-offline save failure also preserves draft once daemon returns.
  save().click();
  kiri.on({ type: "proxy", error: "connection refused", saved: false });
  eq(ui.pxPoolDirty, true, "dirty kept when daemon offline");
  eq(ui.pxDraft.pool, "10.202.0.0/16", "draft kept when daemon offline");
  kiri.on(proxyEvent("172.16.0.0/12", "172.17.0.0/16"));
  eq(field().value, "10.202.0.0/16", "draft restored when daemon returns");

  // Retry succeeds.
  sent.length = 0;
  save().click();
  const retry = sent.find((x) => x.type === "setproxy");
  eq([retry?.value?.pool, retry?.value?.mode, retry?.value?.http], ["10.202.0.0/16", "custom", "http://proxy.corp:3128"], "retry payload");
  kiri.on(proxySaved(true, "10.202.0.0/16", "10.202.0.0/24", {
    settings: { mode: "custom", http: "http://proxy.corp:3128", https: "", no_proxy: "", containers: false },
  }));
  eq([field().value, ui.pxPoolDirty, ui.pxDirty], ["10.202.0.0/16", false, false], "settled after retry");
});
t("further edits during an in-flight save are not overwritten by its reply", () => {
  kiri.on(proxyEvent("172.16.0.0/12", "172.17.0.0/16"));
  network();
  put("10.203.0.0/16");
  save().click();
  put("10.204.0.0/16");
  kiri.on(proxySaved(true, "10.203.0.0/16", "10.203.0.0/24"));
  eq(field().value, "10.204.0.0/16", "newer edit preserved");
  eq(ui.pxPoolDirty, true, "dirty kept for newer edit");
  save().click();
  kiri.on(proxySaved(true, "10.204.0.0/16", "10.204.0.0/24"));
  eq([field().value, ui.pxPoolDirty], ["10.204.0.0/16", false], "newer edit settled");
});
t("Save sends modified pool even if pxPoolDirty was cleared", () => {
  kiri.on(proxyEvent("172.16.0.0/12", "172.17.0.0/16"));
  network();
  field().value = "10.205.0.0/16";
  ui.pxPoolDirty = false;
  sent.length = 0;
  save().click();
  const m = sent.find((x) => x.type === "setproxy");
  eq(m?.value?.pool, "10.205.0.0/16", "modified pool sent despite clean dirty flag");
  // If that save fails, the modified pool must still be preserved for retry.
  kiri.on(proxySaved(false, "172.16.0.0/12", "172.17.0.0/16"));
  eq(field().value, "10.205.0.0/16", "modified pool preserved after failed save");
  eq(ui.pxPoolDirty, true, "dirty restored when modified pool was sent");
  save().click();
  kiri.on(proxySaved(true, "10.205.0.0/16", "10.205.0.0/24"));
  eq([field().value, ui.pxPoolDirty], ["10.205.0.0/16", false], "modified pool settled");
});
t("background redraws keep #px-pool and proxy input focus and selection", () => {
  kiri.on(proxyEvent("172.16.0.0/12", "172.17.0.0/16"));
  network();
  const f = field();
  f.focus();
  put("10.206.0.0/16");
  f.setSelectionRange(3, 6);
  // Trigger a Settings redraw while typing (e.g. background lists or proxy refresh after draft changed).
  kiri.on({ type: "lists", containers: [], images: [], volumes: [], networks: [] });
  render();
  eq(document.activeElement?.id, "px-pool", "px-pool stays focused");
  eq(field().value, "10.206.0.0/16", "px-pool value preserved");
  eq([field().selectionStart, field().selectionEnd], [3, 6], "px-pool selection preserved");
  kiri.on(proxyEvent("172.16.0.0/12", "172.17.0.0/16"));
  eq(document.activeElement?.id, "px-pool", "px-pool stays focused across proxy refresh");
  eq(field().value, "10.206.0.0/16", "px-pool value preserved across proxy refresh");
  eq([field().selectionStart, field().selectionEnd], [3, 6], "px-pool selection preserved across proxy refresh");

  // Proxy input preserves focus and caret across redraws too.
  document.querySelector('#content [data-pxmode="custom"]').click();
  const http = document.getElementById("px-http");
  http.focus();
  http.value = "http://proxy.corp:3128";
  http.dispatchEvent(new Event("input", { bubbles: true }));
  http.setSelectionRange(7, 12);
  kiri.on({ type: "lists", containers: [], images: [], volumes: [], networks: [] });
  render();
  const httpAfter = document.getElementById("px-http");
  eq(document.activeElement?.id, "px-http", "px-http stays focused");
  eq(httpAfter?.value, "http://proxy.corp:3128", "px-http value preserved");
  eq([httpAfter?.selectionStart, httpAfter?.selectionEnd], [7, 12], "px-http selection preserved");

  // Clean up dirty state before the engine-without-pool test.
  ui.pxPoolDirty = false;
  ui.pxDirty = false;
});
t("an engine without the setting shows no row", () => {
  const e = proxyEvent(); delete e.pool;
  kiri.on(e);
  network();
  if (field()) throw new Error("row shown");
  sent.length = 0;
  save().click();
  const m = sent.find((x) => x.type === "setproxy");
  if (!m || "pool" in m.value) throw new Error("sent " + JSON.stringify(m));
  kiri.on({ ...e, saved: true });
});
report([...R, ...items.map((x) => "ITEM " + x)]);
