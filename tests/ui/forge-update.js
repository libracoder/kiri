// parity: macos windows linux
// Settings → Builds, Settings → About, status bar, and #updcard handle
// independent kiri-forge updates across Option A states (Forge-only card,
// dual Kiri + Forge card, installing, updated, snooze/skip/hide, notes,
// and error retry).
const R = [];
const t = (name, fn) => { try { fn(); R.push("PASS " + name); } catch (e) { R.push("FAIL " + name + ": " + e.message); } };
const eq = (a, b, m) => { if (JSON.stringify(a) !== JSON.stringify(b)) throw new Error(m + ": got " + JSON.stringify(a) + " want " + JSON.stringify(b)); };
const click = (el) => el.dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true }));

kiri.on({ type: "status", version: "0.3.0", app: "Kiri", ours: "kiri", context: "kiri" });
prefs.tab = "builds";
show("settings");
kiri.on({ type: "buildwith", with: "kiri", ready: true, taken: true });
kiri.on({ type: "builder", state: "running", size: 120000000, cache: 0 });
kiri.on({ type: "buildersettings", cache_gb: null, default_cache_gb: 20, cache_limit: 21474836480, idle_secs: 300, overridden: false });
kiri.on({
  type: "nativebuild",
  native: true,
  forge: { installed: true, version: "0.1.1", bundled_version: "0.1.1", worker_running: true, update: null },
});
sent.length = 0;

t("shows installed Forge version and Check now action", () => {
  const row = document.querySelector("[data-forgerow]");
  if (!row) throw new Error("missing [data-forgerow]");
  eq(row.textContent.includes("Forge"), true, "mentions Forge");
  eq(row.textContent.includes("0.1.1"), true, "shows 0.1.1");
  eq(!!row.querySelector("[data-forgecheck]"), true, "has Check now button");
});

t("Check now displays update in Builds, #updcard State 2, and status bar", () => {
  click(document.querySelector("[data-forgecheck]"));
  eq(sent.map((m) => m.cmd), ["forgecheck"], "sent forgecheck");
  eq(document.querySelector("[data-forgerow]").textContent.includes("Checking"), true, "shows Checking…");

  kiri.on({
    type: "forgecheck",
    installed: true,
    current: "0.1.1",
    latest: "0.1.2",
    update_available: true,
    manual: true,
    notes: "## New\n- Faster COPY layer splicing",
    size: 3145728,
  });
  const row = document.querySelector("[data-forgerow]");
  eq(row.textContent.includes("0.1.2 available"), true, "shows 0.1.2 available pill");
  eq(!!row.querySelector("[data-forgeupdate]"), true, "shows Update Forge button");

  const card = document.querySelector("#updcard .updcard");
  if (!card) throw new Error("missing #updcard");
  eq(card.textContent.includes("Kiri Forge 0.1.2 is available"), true, "State 2 title");
  eq(card.textContent.includes("No restart needed. Your containers keep running."), true, "State 2 reassurance");
  eq(!!card.querySelector("#updcard [data-forgeupdate]"), true, "State 2 Update Forge button");

  const sbUpd = document.querySelector("#statusbar .upd[data-forgeupd='show']");
  if (!sbUpd) throw new Error("missing status bar Forge update chip");
  eq(sbUpd.textContent.includes("Forge 0.1.1 → 0.1.2"), true, "status bar chip text");
});

t("hide and snooze hide #updcard while status bar chip restores it", () => {
  sent.length = 0;
  click(document.querySelector("#updcard [data-forgeupd='hide']"));
  eq(document.querySelector("#updcard .updcard"), null, "card hidden on ×");
  click(document.querySelector("#statusbar .upd[data-forgeupd='show']"));
  if (!document.querySelector("#updcard .updcard")) throw new Error("status bar chip did not re-show card");

  click(document.querySelector("#updcard [data-forgeupd='snooze']"));
  eq(!!document.querySelector("#updcard [data-forgeupd='snooze1']"), true, "shows Tomorrow");
  eq(!!document.querySelector("#updcard [data-forgeupd='snooze7']"), true, "shows In a week");
  click(document.querySelector("#updcard [data-forgeupd='snooze1']"));
  eq(document.querySelector("#updcard .updcard"), null, "card hidden on Snooze");
  eq(sent.some((m) => m.type === "setpref" && m.name === "forgeSnoozeUntil" && m.value > Date.now()), true, "persists forgeSnoozeUntil");

  click(document.querySelector("#statusbar .upd[data-forgeupd='show']"));
  if (!document.querySelector("#updcard .updcard")) throw new Error("status bar chip did not re-show snoozed card");
});

t("What's new modal opens for Forge and closes", () => {
  click(document.querySelector("#updcard [data-forgeupd='notes']"));
  const dlg = document.querySelector(".wn-dialog");
  if (!dlg) throw new Error("missing What's new modal");
  eq(dlg.textContent.includes("What's new in Kiri Forge 0.1.2"), true, "modal heading");
  eq(dlg.textContent.includes("No restart needed. Your containers keep running."), true, "modal says containers keep running");
  eq(dlg.textContent.includes("Faster COPY layer splicing"), true, "modal notes");
  eq(!!dlg.querySelector("[data-wn='forgeupdate']"), true, "modal has Update Forge button");
  click(dlg.querySelector("[data-wn='close']"));
  eq(document.querySelector(".wn-dialog"), null, "modal closed");
});

t("State 1 shows Kiri primary with Forge dual-sep footer when both are available", () => {
  kiri.on({
    type: "update",
    manual: true,
    current: "0.3.0",
    release: { version: "0.3.1", notes: "## New\n- Engine improvements", notes_url: "" },
  });
  const card = document.querySelector("#updcard .updcard");
  if (!card) throw new Error("missing dual card");
  eq(card.textContent.includes("Kiri 0.3.1 is available"), true, "Kiri primary");
  const dual = card.querySelector(".dual-sep");
  if (!dual) throw new Error("missing .dual-sep footer");
  eq(dual.textContent.includes("Forge 0.1.2 is also out (no restart)"), true, "dual footer copy");
  eq(!!dual.querySelector("[data-forgeupdate]"), true, "dual footer Update Forge only button");
});

t("State 3 installing and error retry, then State 4 updated across About & Builds", () => {
  sent.length = 0;
  click(document.querySelector("#updcard .dual-sep [data-forgeupdate]"));
  eq(sent.map((m) => m.cmd), ["forgeupdate"], "sent forgeupdate from dual card");

  const busyCard = document.querySelector("#updcard .updcard");
  eq(busyCard.textContent.includes("Updating Kiri Forge to 0.1.2"), true, "State 3 title");
  eq(busyCard.textContent.includes("Running containers stay untouched"), true, "State 3 keep line");
  eq(!!busyCard.querySelector(".stripe"), true, "State 3 indeterminate progress bar");
  eq(document.querySelector("#statusbar .upd").textContent.includes("Updating Forge"), true, "status bar updating chip");
  eq(document.querySelector("[data-forgerow]").textContent.includes("Installing"), true, "Builds row shows Installing…");

  // Transient error shows Try again cleanly.
  kiri.on({ type: "forgeupdated", error: "connection reset" });
  eq(document.querySelector("[data-forgerow] [data-forgeupdate]").textContent.trim(), "Try again", "row shows Try again");

  // Retry succeeds.
  sent.length = 0;
  click(document.querySelector("[data-forgerow] [data-forgeupdate]"));
  eq(sent.map((m) => m.cmd), ["forgeupdate"], "retried forgeupdate");

  kiri.on({
    type: "nativebuild",
    native: true,
    forge: { installed: true, version: "0.1.2", bundled_version: "0.1.1", worker_running: true, update: null },
  });
  kiri.on({ type: "forgeupdated", updated_to: "0.1.2" });

  const doneCard = document.querySelector("#updcard .updcard");
  eq(doneCard.textContent.includes("Kiri Forge updated to 0.1.2"), true, "State 4 title");
  eq(doneCard.textContent.includes("Already in use. No restart needed."), true, "State 4 subtitle");
  eq(!!document.querySelector("#updcard .ic.ok"), true, "State 4 ok icon");
  eq(document.querySelector("#statusbar .upd.ok").textContent.includes("Forge 0.1.2 live"), true, "status bar live chip");
  eq(document.querySelector("#statusbar .upd.ok").title, "Already in use. No restart needed.", "and its tooltip");

  // Dismissing State 4 reveals the still-available Kiri 0.3.1 card again.
  click(document.querySelector("#updcard [data-forgeupd='dismiss']"));
  eq(document.querySelector("#updcard .updcard").textContent.includes("Kiri 0.3.1 is available"), true, "returns to Kiri card");

  // Settings → Builds and Settings → About share the exact Forge row state.
  const buildsRow = document.querySelector("[data-forgerow]");
  eq(buildsRow.textContent.includes("0.1.2"), true, "Builds updated to 0.1.2");
  eq(buildsRow.textContent.includes("Up to date"), true, "Builds shows Up to date");
  eq(buildsRow.querySelector("[data-forgeupdate]"), null, "Builds button gone");

  kiri.on({ type: "about", app: "0.3.0", running: true, engine: "0.3.0", api: "1.47", kernel: "6.12", cpus: 4, memory: 8e9, awake: true });
  kiri.on({ type: "updatestate", state: "uptodate", current: "0.3.0", checked: Date.now() });
  click(document.querySelector('[data-stab="about"]'));
  const aboutRows = document.querySelectorAll(".pane.about .updrow");
  eq(aboutRows.length, 2, "About renders both Kiri and Forge tracks");
  const aboutForge = document.querySelector(".pane.about [data-forgerow]");
  eq(aboutForge.textContent.includes("Forge"), true, "About track names Forge");
  eq(aboutForge.textContent.includes("0.1.2"), true, "About track shows 0.1.2");
  eq(aboutForge.textContent.includes("Up to date"), true, "About track shows Up to date");
  eq([aboutForge.textContent.includes("Already in use. No restart needed."), aboutForge.textContent.includes("hot-swapped")], [true, false], "About track says no restart is needed, in plain words");
});

t("Skip suppresses Forge card and status bar chip until next manual check", () => {
  ui.upd = null;
  ui.forgeJustUpdated = null;
  kiri.on({
    type: "forgecheck",
    installed: true,
    current: "0.1.2",
    latest: "0.1.3",
    update_available: true,
    manual: false,
    notes: "Bug fix",
  });
  eq(!!document.querySelector("#updcard [data-forgeupd='skip']"), true, "Skip button shown");
  sent.length = 0;
  click(document.querySelector("#updcard [data-forgeupd='skip']"));
  eq(sent.some((m) => m.type === "setpref" && m.name === "forgeSkip" && m.value === "0.1.3"), true, "saved forgeSkip");
  eq(document.querySelector("#updcard .updcard"), null, "card hidden after skip");
  eq(document.querySelector("#statusbar .upd[data-forgeupd='show']"), null, "status bar chip hidden after skip");

  // Manual Check now restores the skipped release.
  kiri.on({
    type: "forgecheck",
    installed: true,
    current: "0.1.2",
    latest: "0.1.3",
    update_available: true,
    manual: true,
    notes: "Bug fix",
  });
  eq(!!document.querySelector("#updcard [data-forgeupdate]"), true, "manual check restores card after skip");
});

t("a Forge update whose feed has no notes: What's new opens that release on GitHub", () => {
  kiri.on({ type: "forgecheck", installed: true, current: "0.1.1", latest: "0.1.3", update_available: true, manual: true, notes: "", size: 3145728 });
  const b = document.querySelector("#updcard [data-forgeupd='notes']");
  eq(!!b, true, "What's new is on the card");
  eq(document.querySelector(".wn-dialog"), null, "no window of notes");
  sent.length = 0;
  click(b);
  eq(sent.filter((m) => m.cmd === "updatenotes").map((m) => m.name), ["https://github.com/libracoder/kiri-forge/releases/tag/v0.1.3"], "opens the release");
  eq(document.querySelector(".wn-dialog"), null, "still no window");
});

report(R);
