// Settings -> Resources: macOS VM backend (Auto / HVF / VZ, #1769) selector:
// switching between Auto, HVF, and VZ enables Save and sends vmm, pending
// backend mismatch offers Restart VM, selecting HVF blocks nested
// virtualization cleanly and sends nested_virtualization: false, switching
// back from HVF restores draft state, unsupported Macs disable HVF, env
// override locks all buttons, and Linux/Windows omit the row.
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
const saved = () => {
  const before = sent.length;
  document.getElementById("res-save").click();
  const msg = sent.slice(before).find((m) => m.cmd === "setresources");
  if (!msg) throw new Error("setresources not sent");
  return msg.value;
};

res({
  vmm: "auto",
  effective_vmm: "hvf",
  running_vmm: "hvf",
  vmm_hvf_supported: true,
  nested_virtualization: false,
  running_nested_virtualization: false,
  nested_virtualization_supported: true,
  nested_virtualization_hw_supported: true,
});
prefs.tab = "resources";
show("settings");

t("Supported Mac renders Auto/HVF/VZ buttons and saves VZ selection", () => {
  const autoBtn = document.querySelector('[data-resvmm="auto"]');
  const hvfBtn = document.querySelector('[data-resvmm="hvf"]');
  const vzBtn = document.querySelector('[data-resvmm="vz"]');
  if (!autoBtn || !hvfBtn || !vzBtn) throw new Error("missing VM backend buttons");
  eq(autoBtn.getAttribute("aria-pressed"), "true", "Auto initially pressed");
  eq(hvfBtn.disabled, false, "HVF enabled on Apple Silicon macOS 15+");
  eq(document.getElementById("res-save").disabled, true, "Save disabled before change");
  if (document.getElementById("res-restart")) throw new Error("no restart button while running matches effective");
  vzBtn.click();
  eq(document.querySelector('[data-resvmm="vz"]').getAttribute("aria-pressed"), "true", "VZ pressed after click");
  eq(document.getElementById("res-save").disabled, false, "Save enabled after switching to VZ");
  eq(saved(), { cpus: 4, memory_mib: 8192, vmm: "vz", nested_virtualization: false }, "setresources payload for VZ");
});

t("Effective backend differing from running VM offers Restart VM", () => {
  res({
    vmm: "vz",
    effective_vmm: "vz",
    running_vmm: "hvf",
    vmm_hvf_supported: true,
    nested_virtualization: false,
    running_nested_virtualization: false,
    nested_virtualization_supported: true,
    nested_virtualization_hw_supported: true,
  });
  if (!document.getElementById("res-restart")) throw new Error("missing Restart VM button");
});

t("Selecting HVF while nested virtualization is on disables nested, sends false, and reverts cleanly", () => {
  res({
    vmm: "auto",
    effective_vmm: "vz",
    running_vmm: "vz",
    vmm_hvf_supported: true,
    nested_virtualization: true,
    running_nested_virtualization: true,
    nested_virtualization_supported: true,
    nested_virtualization_hw_supported: true,
  });
  document.querySelector('[data-resvmm="hvf"]').click();
  const nestedOnBtn = document.querySelector('[data-resnested="1"]');
  eq(nestedOnBtn.disabled, true, "nested toggle disabled under HVF");
  eq(nestedOnBtn.getAttribute("aria-pressed"), "false", "nested shown off under HVF");
  eq(document.getElementById("res-save").disabled, false, "Save enabled for HVF");
  eq(saved(), { cpus: 4, memory_mib: 8192, vmm: "hvf", nested_virtualization: false }, "HVF save forces nested_virtualization false");
  // Reverting back to Auto before server reply restores original draft state and disables Save.
  document.querySelector('[data-resvmm="auto"]').click();
  eq(document.querySelector('[data-resnested="1"]').disabled, false, "nested re-enabled on Auto");
  eq(document.querySelector('[data-resnested="1"]').getAttribute("aria-pressed"), "true", "nested restored to On");
  eq(document.getElementById("res-save").disabled, true, "Save disabled after reverting to Auto");
});

t("Switching from pinned HVF to VZ unlocks nested virtualization in the same save", () => {
  res({
    vmm: "hvf",
    effective_vmm: "hvf",
    running_vmm: "hvf",
    vmm_hvf_supported: true,
    nested_virtualization: false,
    running_nested_virtualization: false,
    nested_virtualization_supported: false,
    nested_virtualization_hw_supported: true,
  });
  eq(document.querySelector('[data-resnested="1"]').disabled, true, "nested starts disabled when pinned to HVF");
  document.querySelector('[data-resvmm="vz"]').click();
  eq(document.querySelector('[data-resnested="1"]').disabled, false, "nested unlocks after choosing VZ");
  document.querySelector('[data-resnested="1"]').click();
  eq(saved(), { cpus: 4, memory_mib: 8192, vmm: "vz", nested_virtualization: true }, "single save enables VZ + nested");
});

t("Unsupported Mac disables HVF button and explains requirement", () => {
  res({
    vmm: "auto",
    effective_vmm: "vz",
    running_vmm: "vz",
    vmm_hvf_supported: false,
    nested_virtualization: false,
    running_nested_virtualization: false,
    nested_virtualization_supported: false,
    nested_virtualization_hw_supported: false,
  });
  eq(document.querySelector('[data-resvmm="hvf"]').disabled, true, "HVF disabled on unsupported Mac");
  eq(document.querySelector('[data-resvmm="vz"]').disabled, false, "VZ stays enabled");
  const text = document.querySelector('[data-resvmm="hvf"]').closest(".pref").textContent;
  if (!text.includes("Hypervisor.framework requires Apple Silicon")) throw new Error("missing unsupported HVF text: " + text);
});

t("KIRI_VMM env override disables all backend buttons and omits vmm from Save", () => {
  res({
    vmm: "vz",
    effective_vmm: "vz",
    running_vmm: "vz",
    vmm_hvf_supported: true,
    vmm_env: true,
    nested_virtualization: false,
    running_nested_virtualization: false,
    nested_virtualization_supported: true,
    nested_virtualization_hw_supported: true,
  });
  for (const b of document.querySelectorAll("[data-resvmm]")) eq(b.disabled, true, `button ${b.dataset.resvmm} disabled under KIRI_VMM`);
  const text = document.querySelector('[data-resvmm="auto"]').closest(".pref").textContent;
  if (!text.includes("KIRI_VMM")) throw new Error("missing KIRI_VMM mention");
  const cpus = document.getElementById("res-cpus");
  cpus.value = "6";
  cpus.dispatchEvent(new Event("input", { bubbles: true }));
  eq(saved(), { cpus: 6, memory_mib: 8192, nested_virtualization: false }, "Save omits vmm when env-overridden");
});

t("Inherited vmm=hvf on an unsupported Mac omits unchanged vmm so CPU saves succeed", () => {
  res({
    vmm: "hvf",
    effective_vmm: "vz",
    running_vmm: "vz",
    vmm_hvf_supported: false,
    nested_virtualization: false,
    running_nested_virtualization: false,
    nested_virtualization_supported: false,
    nested_virtualization_hw_supported: false,
  });
  const cpus = document.getElementById("res-cpus");
  cpus.value = "6";
  cpus.dispatchEvent(new Event("input", { bubbles: true }));
  eq(saved(), { cpus: 6, memory_mib: 8192 }, "unchanged unsupported vmm and unsupported nested omitted from Save");
});

t("CPU-only save while HVF is already pinned preserves previously saved nested_virtualization", () => {
  res({
    vmm: "hvf",
    effective_vmm: "hvf",
    running_vmm: "hvf",
    vmm_hvf_supported: true,
    nested_virtualization: true,
    running_nested_virtualization: false,
    nested_virtualization_supported: false,
    nested_virtualization_hw_supported: true,
  });
  const cpus = document.getElementById("res-cpus");
  cpus.value = "6";
  cpus.dispatchEvent(new Event("input", { bubbles: true }));
  eq(saved(), { cpus: 6, memory_mib: 8192 }, "CPU-only save while pinned to HVF omits nested_virtualization");
});

t("Inherited nested_virtualization=true on unsupported hardware omits nested on CPU save and VZ switch", () => {
  res({
    vmm: "hvf",
    effective_vmm: "hvf",
    running_vmm: "hvf",
    vmm_hvf_supported: true,
    nested_virtualization: true,
    running_nested_virtualization: false,
    nested_virtualization_supported: false,
    nested_virtualization_hw_supported: false,
    nested_virtualization_reason: "not available with the Hypervisor.framework backend",
  });
  const cpus = document.getElementById("res-cpus");
  cpus.value = "6";
  cpus.dispatchEvent(new Event("input", { bubbles: true }));
  eq(saved(), { cpus: 6, memory_mib: 8192 }, "CPU save omits unsupported inherited nested_virtualization");
  document.querySelector('[data-resvmm="vz"]').click();
  const nestedText = document.querySelector('[data-resnested="1"]').closest(".pref").textContent;
  if (!nestedText.includes("requires Apple M3 or newer")) throw new Error("expected hardware reason after draft VZ switch, got: " + nestedText);
  eq(saved(), { cpus: 6, memory_mib: 8192, vmm: "vz" }, "VZ switch omits unsupported inherited nested_virtualization");
});

t("KIRI_VMM=hvf env override on capable Mac shows HVF reason and preserves saved nested_virtualization on CPU save", () => {
  res({
    vmm: "hvf",
    effective_vmm: "hvf",
    running_vmm: "hvf",
    vmm_hvf_supported: true,
    vmm_env: true,
    nested_virtualization: true,
    running_nested_virtualization: false,
    nested_virtualization_supported: false,
    nested_virtualization_hw_supported: true,
  });
  const nestedText = document.querySelector('[data-resnested="1"]').closest(".pref").textContent;
  if (!nestedText.includes("Unavailable with Hypervisor.framework")) throw new Error("expected HVF reason under KIRI_VMM=hvf, got: " + nestedText);
  const cpus = document.getElementById("res-cpus");
  cpus.value = "6";
  cpus.dispatchEvent(new Event("input", { bubbles: true }));
  eq(saved(), { cpus: 6, memory_mib: 8192 }, "KIRI_VMM=hvf omits both vmm and nested_virtualization");
});

t("KIRI_NESTED_VIRTUALIZATION env override omits nested_virtualization when switching to VZ", () => {
  res({
    vmm: "auto",
    effective_vmm: "vz",
    running_vmm: "vz",
    vmm_hvf_supported: true,
    nested_virtualization: true,
    running_nested_virtualization: true,
    nested_virtualization_supported: true,
    nested_virtualization_hw_supported: true,
    nested_virtualization_env: true,
  });
  document.querySelector('[data-resvmm="vz"]').click();
  eq(saved(), { cpus: 4, memory_mib: 8192, vmm: "vz" }, "env-overridden nested_virtualization omitted from Save");
});

t("Linux/Windows payloads without vmm omit the VM backend row", () => {
  res({
    nested_virtualization: true,
    running_nested_virtualization: true,
    nested_virtualization_supported: true,
    nested_virtualization_readonly: true,
  });
  if (document.querySelector("[data-resvmm]")) throw new Error("VM backend row should be omitted when payload has no vmm");
});

report(R);
