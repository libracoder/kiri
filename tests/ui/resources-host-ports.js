// Settings -> Resources: host network ports (#1405). The row is there when
// the engine reports the setting and is not read-only; switching it on sends
// "all" (or the list it had), switching it off sends "off" and nothing is
// sent while it matches what is saved; an environment variable locks it; a
// read-only engine (not macOS) keeps the row disabled, as nested virtualization
// does; a saved allowlist is shown and comes back after Off -> Save -> On.
const R = [];
const t = (name, fn) => { try { fn(); R.push("PASS " + name); } catch (e) { R.push("FAIL " + name + ": " + e.message); } };
const eq = (a, b, what) => { if (JSON.stringify(a) !== JSON.stringify(b)) throw new Error(`${what}: got ${JSON.stringify(a)}, want ${JSON.stringify(b)}`); };
const res = (extra) => kiri.on({
  type: "resources",
  cpus: 4,
  memory_mib: 8192,
  running_cpus: 4,
  running_memory_mib: 8192,
  awake: true,
  max_cpus: 12,
  max_memory_mib: 32768,
  overridden: false,
  ...extra,
});
const toggle = () => {
  const on = document.querySelector('[data-reshostports="1"]');
  const off = document.querySelector('[data-reshostports="0"]');
  if (!on || !off) throw new Error("missing host network ports toggle");
  return [on, off];
};
const saved = () => {
  const before = sent.length;
  document.getElementById("res-save").click();
  const msg = sent.slice(before).find((m) => m.cmd === "setresources");
  if (!msg) throw new Error("setresources not sent");
  return msg.value;
};

res({ host_network_ports: "off" });
prefs.tab = "resources";
show("settings");

t("Off by default: On enables Save and sends all", () => {
  const [on] = toggle();
  if (!on.closest(".pref").textContent.includes("--network host")) throw new Error("missing --network host mention");
  eq(document.getElementById("res-save").disabled, true, "Save disabled before change");
  on.click();
  eq(document.getElementById("res-save").disabled, false, "Save enabled after switching on");
  eq(saved(), { cpus: 4, memory_mib: 8192, host_network_ports: "all" }, "setresources payload");
});

t("A saved list comes back when switched off and on again", () => {
  res({ host_network_ports: "8080,9000" });
  const [on, off] = toggle();
  eq(on.getAttribute("aria-pressed"), "true", "On for a saved list");
  off.click();
  eq(saved().host_network_ports, "off", "Off is sent");
  res({ host_network_ports: "off" });
  const [onAgain] = toggle();
  onAgain.click();
  eq(saved().host_network_ports, "8080,9000", "On again brings back the saved list");

  res({ host_network_ports: "8080,9000" });
  const text = document.querySelector('[data-reshostports="1"]').closest(".pref").textContent;
  if (!text.includes("8080,9000")) throw new Error("active port list not shown: " + text);
});

t("An environment variable locks the toggle and names itself", () => {
  res({ host_network_ports: "all", host_network_ports_env: true });
  const [on, off] = toggle();
  eq([on.disabled, off.disabled], [true, true], "both disabled");
  if (!on.closest(".pref").textContent.includes("KIRI_HOST_NETWORK_PORTS")) throw new Error("missing env var mention");
});

t("A read-only engine keeps the row disabled, and Save leaves the setting out", () => {
  res({ host_network_ports: "off", host_network_ports_readonly: true });
  const [on, off] = toggle();
  eq([on.disabled, off.disabled], [true, true], "both disabled on a read-only engine");
  const cpus = document.getElementById("res-cpus");
  cpus.value = "6";
  cpus.dispatchEvent(new Event("input", { bubbles: true }));
  eq(saved(), { cpus: 6, memory_mib: 8192 }, "read-only Save omits host_network_ports");
});

t("Saving only the host network ports does not ask for a VM restart", () => {
  res({ host_network_ports: "off", awake: false });
  ui.vm = "running";
  const [on] = toggle();
  on.click();
  saved();
  if (document.getElementById("res-restart")) throw new Error("restart offered for a setting that applies at once");
});

report(R);
