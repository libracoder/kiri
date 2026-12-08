// parity: macos windows linux
// Settings → About and toast notifications avoid duplicate error spam when
// Kiri and Forge update checks fail with the same blocked-TLS error (#1278).
const R = [];
const t = (name, fn) => { try { fn(); R.push("PASS " + name, "ITEM " + name); } catch (e) { R.push("FAIL " + name + ": " + e.message); } };
const eq = (a, b, m) => { if (JSON.stringify(a) !== JSON.stringify(b)) throw new Error(m + ": got " + JSON.stringify(a) + " want " + JSON.stringify(b)); };

const TLS_MSG = "Couldn't reach download.runkiri.com: the connection was interrupted before a secure session started. A firewall, VPN or web filter may be blocking it.";

kiri.on({ type: "status", version: "0.3.0", dev: false, share: false, app: "Kiri", ours: "kiri", context: "kiri" });
kiri.on({ type: "about", app: "0.3.0", running: true, engine: "0.3.0", api: "1.47", kernel: "6.12", cpus: 4, memory: 8e9, awake: true });
kiri.on({
  type: "nativebuild",
  native: true,
  forge: { installed: true, version: "0.1.3", bundled_version: "0.1.3", worker_running: true, update: null },
});

t("Settings -> About shows full error once when Kiri and Forge fail with the same message", () => {
  prefs.tab = "about";
  show("settings");

  kiri.on({ type: "updatestate", state: "error", current: "0.3.0", error: TLS_MSG, checked: Date.now() });
  kiri.on({ type: "forgecheck", manual: true, error: TLS_MSG });

  const pane = document.querySelector(".pane.about");
  const rows = pane.querySelectorAll(".updrow");
  eq(rows.length, 2, "renders both Kiri and Forge rows");
  eq(rows[0].textContent.includes(TLS_MSG), true, "Kiri row shows full plain-language TLS error");
  eq(rows[1].textContent.includes(TLS_MSG), false, "Forge row does not duplicate the same long error");
  eq(rows[1].textContent.includes("Failed"), true, "Forge row shows concise Failed status");
  eq(rows[1].querySelector("[title]")?.getAttribute("title"), TLS_MSG, "Forge row keeps full error in tooltip");
});

t("Settings -> About keeps distinct Forge error and Settings -> Builds always shows full Forge error", () => {
  const otherErr = "http status: 500";
  kiri.on({ type: "forgecheck", manual: true, error: otherErr });
  const aboutForge = document.querySelector(".pane.about [data-forgerow]");
  eq(aboutForge.textContent.includes(otherErr), true, "distinct Forge error shows in full on About");

  kiri.on({ type: "forgecheck", manual: true, error: TLS_MSG });
  prefs.tab = "builds";
  show("settings");
  kiri.on({ type: "buildwith", with: "kiri", ready: true, taken: true });
  kiri.on({ type: "builder", state: "running", size: 120000000, cache: 0 });
  const buildsForge = document.querySelector("[data-forgerow]");
  eq(buildsForge.textContent.includes(TLS_MSG), true, "Builds tab shows full Forge error without Kiri row");
});

t("Duplicate error toasts across notice and updateerror collapse to one toast", () => {
  document.querySelectorAll("#toasts > *").forEach((el) => el.remove());

  kiri.on({ type: "notice", kind: "error", text: `Couldn't check for updates: ${TLS_MSG}` });
  kiri.on({ type: "notice", kind: "error", text: `Couldn't check for updates: ${TLS_MSG}` });
  kiri.on({ type: "updateerror", error: TLS_MSG });
  kiri.on({ type: "notice", kind: "error", text: `Couldn't download it: ${TLS_MSG}` });

  const errToasts = [...document.querySelectorAll("#toasts .toast.error:not(.leaving)")];
  eq(errToasts.length, 1, "only one toast shown for identical underlying update error");
  eq(errToasts[0].textContent.includes(TLS_MSG), true, "toast shows plain-language error");

  // Unrelated error still produces its own toast.
  kiri.on({ type: "notice", kind: "error", text: "Could not restart the engine: timeout" });
  eq(document.querySelectorAll("#toasts .toast.error:not(.leaving)").length, 2, "distinct error still toasts");

  // Dismissing the first toast lets a fresh retry show it again.
  errToasts[0].querySelector(".tclose").click();
  kiri.on({ type: "notice", kind: "error", text: `Couldn't check for updates: ${TLS_MSG}` });
  eq(document.querySelectorAll("#toasts .toast.error:not(.leaving)").length, 2, "fresh toast allowed after closing");
});

report(R);
