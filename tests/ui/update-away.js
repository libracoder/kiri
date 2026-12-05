// parity: macos windows linux
// Update first after two weeks away (crates/kiri/src/ui/away.rs): an automatic check that says the
// window hasn't been on screen for 14 days starts the download and opens the whole-window screen;
// Later and Esc leave the screen at any point while keeping the download going in the status bar,
// and a download that stops moving or hits the overall wait cap lets go by itself. Leaving the
// screen hands back to the card and the status bar for good; a failure drops it to the card. A
// manual check, no "away", a skipped or snoozed version: the card as before. Linux's window is
// updated by its package manager: no screen, and no setting for it in Settings › About.
const R = [];
const t = (name, fn) => { try { fn(); R.push("PASS " + name); } catch (e) { R.push("FAIL " + name + ": " + e.message); } };
const eq = (a, b, m) => { if (JSON.stringify(a) !== JSON.stringify(b)) throw new Error(m + ": got " + JSON.stringify(a) + " want " + JSON.stringify(b)); };
const ok = (v, m) => { if (!v) throw new Error(m); };
kiri.on({ type: "status", version: "0.2.2", app: "Kiri", ours: "kiri", context: "kiri" });
const release = { version: "0.3.0", notes: "## New\n- Ports", notes_url: "" };
const gate = () => document.getElementById("updgate");
const up = () => !gate().hidden;
const text = (sel) => gate().querySelector(sel)?.textContent.trim();
const button = (name) => gate().querySelector(`[data-gate="${name}"]`);
const card = () => document.querySelector("#updcard .updcard");
const downloads = () => sent.filter((m) => m.type === "updatedownload").length;
const reset = () => {
  ui.upd = null; ui.updGateLeft = false; ui.restarting = null; drawRestartOverlay();
  prefs.updateSkip = null; prefs.updateSnoozeUntil = null;
  renderUpdate(); sent.length = 0;
};
const checkAway = (days = 16, extra = {}) => kiri.on({ type: "update", manual: false, current: "0.2.2", release, away: days, ...extra });
const pressEsc = () => (document.activeElement || document.body).dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }));

if (LINUX) {
  t("Linux: an update event with away opens no screen and starts no download", () => {
    reset(); checkAway();
    ok(!up(), "the screen opened");
    eq(downloads(), 0, "downloads sent");
    ok(card(), "no card");
    reset(); kiri.on({ type: "updateready", version: "0.3.0", away: 16 });
    ok(!up(), "the ready screen opened");
  });
  t("Linux: Settings › About has no Update first after two weeks away", () => {
    reset(); prefs.updateAuto = true; prefs.tab = "about"; show("settings");
    eq(document.querySelector("[data-updaway]"), null, "the row");
  });
  report(R);
} else {
  t("an automatic check after two weeks away opens the screen and starts the download", () => {
    reset(); checkAway();
    ok(up(), "no screen");
    eq(downloads(), 1, "updatedownload sent");
    eq(ui.upd.phase, "downloading", "phase");
    eq(text("h3"), "Getting Kiri 0.3.0", "title");
    eq([...gate().querySelectorAll(".ver")].map((p) => p.textContent), ["0.2.2", "0.3.0"], "the version you have, then the new one");
    eq(gate().getAttribute("role"), "dialog", "role");
    eq(gate().getAttribute("aria-modal"), "true", "aria-modal");
    eq(document.getElementById(gate().getAttribute("aria-labelledby"))?.textContent.trim(), "Getting Kiri 0.3.0", "its label");
    eq([...gate().querySelectorAll(".acts button")].map((b) => b.textContent.trim()), ["Later"], "Later button while downloading");
    eq(document.activeElement, button("later"), "focus on Later while downloading");
    eq(card(), null, "the corner card under it");
    eq(document.querySelector(".scrim .wn-dialog"), null, "What's new opened over it");
    eq(getComputedStyle(gate().querySelector(".masc")).animationName, "bob", "the mascot moves while downloading");
  });
  t("progress moves the bar and the line where they are", () => {
    const h3 = gate().querySelector("h3"), bar = gate().querySelector(".bar i");
    kiri.on({ type: "updateprogress", got: 30 * 1048576, total: 60 * 1048576 });
    eq(bar.style.width, "50%", "bar");
    ok(text(".meta").startsWith("30.0 of 60.0 MB"), "line: " + text(".meta"));
    kiri.on({ type: "updateprogress", got: 45 * 1048576, total: 60 * 1048576 });
    eq(bar.style.width, "75%", "bar");
    ok(gate().querySelector("h3") === h3 && gate().querySelector(".bar i") === bar, "the screen was drawn again");
    eq(card(), null, "the corner card under it");
  });
  t("the download done: Update ready, Restart to update and Later, no corner card", () => {
    kiri.on({ type: "updateready", version: "0.3.0" });
    ok(up(), "the screen went");
    eq(text("h3"), "Update ready", "title");
    eq(text(".sub"), "Restart Kiri to finish. Running containers stop, and those with a restart policy start again.", "line");
    eq([...gate().querySelectorAll(".acts button")].map((b) => b.textContent.trim()), ["Restart to update", "Later"], "buttons");
    eq(text(".foot"), "Later installs it when you quit Kiri.", "foot");
    const bar = gate().querySelector(".bar"), fill = gate().querySelector(".bar i");
    eq(Math.round(fill.getBoundingClientRect().width), Math.round(bar.getBoundingClientRect().width), "the bar is full");
    eq(getComputedStyle(fill).backgroundColor, getComputedStyle(gate().querySelector(".meta .done")).color, "the bar and its line are the same green");
    eq(text(".meta"), "Kiri 0.3.0 is ready to install", "the line under the bar");
    ok(gate().querySelector(".meta .done svg"), "no tick at the end of the line");
    eq(document.activeElement, button("restart"), "focus on Restart to update");
    ok(gate().classList.contains("ready") && !gate().classList.contains("down"), "still moving");
    eq(getComputedStyle(gate().querySelector(".masc")).animationName, "none", "the mascot still moves");
    eq(document.querySelector('#updcard [data-upd="restart"]'), null, "the corner card under it");
  });
  t("Restart to update sends updaterestart; an error drops the screen to the card", () => {
    button("restart").click();
    ok(sent.some((m) => m.type === "updaterestart"), "sent " + sent.map((m) => m.type));
    ok(!document.getElementById("rscrim").hidden, "no Restarting overlay");
    kiri.on({ type: "updateerror", error: "staged bundle missing" });
    ok(!up(), "the screen stayed");
    ok(document.getElementById("rscrim").hidden, "the overlay stayed");
    ok(card()?.textContent.includes("staged bundle missing"), "the card with the error");
  });
  t("a download that stops moving lets go; it carries on to the corner card", () => {
    reset(); checkAway();
    ok(GATE_STALL_MS >= 15000, "lets go too soon for a slow start");
    ok(GATE_MAX_MS >= GATE_STALL_MS && GATE_MAX_MS <= 120000, "overall wall-clock cap bounded");
    gateLetGo();
    ok(!up(), "the screen stayed");
    eq(ui.upd.phase, "downloading", "the download stopped");
    eq(sent.filter((m) => m.type === "updatecancel").length, 0, "cancelled");
    ok(document.querySelector("#statusbar .upd")?.textContent.includes("Downloading 0.3.0"), "no chip in the status bar");
    kiri.on({ type: "updateprogress", got: 10 * 1048576, total: 60 * 1048576 });
    ok(!up(), "progress brought it back");
    kiri.on({ type: "updateready", version: "0.3.0" });
    ok(!up(), "ready brought it back");
    ok(card()?.textContent.includes("Kiri 0.3.0 is ready to install"), "no ready card");
    // Not again in this page's life, even when a check says away again.
    kiri.on({ type: "updateready", version: "0.3.0", away: 16 });
    ok(!up(), "it came back");
  });
  t("Later during downloading dismisses the screen and never re-opens it on progress or ready", () => {
    reset(); checkAway();
    ok(up(), "no screen");
    button("later").click();
    ok(!up(), "Later left the downloading screen up");
    eq(ui.upd.phase, "downloading", "the download stopped");
    eq(sent.filter((m) => m.type === "updatecancel").length, 0, "cancelled");
    ok(document.querySelector("#statusbar .upd")?.textContent.includes("Downloading 0.3.0"), "no chip in the status bar");
    kiri.on({ type: "updateprogress", got: 20 * 1048576, total: 60 * 1048576 });
    ok(!up(), "progress re-opened the screen");
    kiri.on({ type: "updateready", version: "0.3.0", away: 16 });
    ok(!up(), "updateready re-opened the screen");
    ok(card()?.textContent.includes("Kiri 0.3.0 is ready to install"), "no ready card");
  });
  t("the ready screen from a check that found it downloaded; Later leaves it as the card's Later", () => {
    reset(); kiri.on({ type: "updateready", version: "0.3.0", away: 21 });
    ok(up(), "no screen");
    eq(text("h3"), "Update ready", "title");
    eq(downloads(), 0, "downloaded again");
    button("later").click();
    ok(!up(), "the screen stayed");
    eq(ui.upd.hidden, true, "Later");
    eq(card(), null, "the card after Later");
    ok(document.querySelector("#statusbar .upd.ok")?.textContent.includes("0.3.0 ready"), "no ready chip");
  });
  t("Esc is Later while downloading and on the ready screen", () => {
    reset(); checkAway();
    pressEsc();
    ok(!up(), "Esc left the downloading screen up");
    eq(ui.upd.phase, "downloading", "the download stopped");
    eq(sent.filter((m) => m.type === "updatecancel").length, 0, "cancelled");
    kiri.on({ type: "updateprogress", got: 25 * 1048576, total: 60 * 1048576 });
    ok(!up(), "progress re-opened after Esc");
    kiri.on({ type: "updateready", version: "0.3.0", away: 16 });
    ok(!up(), "updateready re-opened after Esc");
    reset();
    // Only a download that is moving keeps the screen: the ready screen and a gone screen let go of nothing.
    kiri.on({ type: "updateready", version: "0.3.0", away: 15 });
    gateLetGo();
    ok(up(), "letting go took the ready screen");
    pressEsc();
    ok(!up(), "the ready screen stayed");
    eq(ui.upd.hidden, true, "Later");
  });
  t("Tab stays on the screen's buttons", () => {
    reset(); checkAway();
    const tab = (shiftKey) => document.activeElement.dispatchEvent(new KeyboardEvent("keydown", { key: "Tab", shiftKey, bubbles: true, cancelable: true }));
    tab(false); eq(document.activeElement, button("later"), "Tab while downloading");
    reset(); kiri.on({ type: "updateready", version: "0.3.0", away: 15 });
    tab(false); eq(document.activeElement, button("later"), "Tab");
    tab(false); eq(document.activeElement, button("restart"), "Tab again");
    tab(true); eq(document.activeElement, button("later"), "Shift+Tab");
  });
  t("no screen for a manual check, without away, for a skipped version or while snoozed", () => {
    reset(); checkAway(16, { manual: true });
    ok(!up(), "manual"); eq(downloads(), 0, "manual download"); ok(card(), "manual: no card");
    reset(); kiri.on({ type: "update", manual: false, current: "0.2.2", release });
    ok(!up(), "no away"); eq(downloads(), 0, "no away download"); ok(card(), "no away: no card");
    reset(); kiri.on({ type: "update", manual: false, current: "0.2.2", release, away: null });
    ok(!up(), "away null");
    reset(); prefs.updateSkip = "0.3.0"; checkAway();
    ok(!up(), "skipped"); eq(downloads(), 0, "skipped download"); eq(card(), null, "skipped card");
    reset(); prefs.updateSnoozeUntil = Date.now() + 86400000; checkAway();
    ok(!up(), "snoozed"); eq(downloads(), 0, "snoozed download");
    reset(); kiri.on({ type: "updateready", version: "0.3.0" });
    ok(!up(), "ready without away"); ok(card(), "ready without away: no card");
  });
  t("a failed download drops the screen to the card with the error", () => {
    reset(); checkAway();
    kiri.on({ type: "updateprogress", got: 5 * 1048576, total: 60 * 1048576 });
    kiri.on({ type: "updateerror", error: "download does not match its SHA-256" });
    ok(!up(), "the screen stayed");
    ok(card()?.textContent.includes("download does not match its SHA-256"), "no card with the error");
    ok(card()?.querySelector('[data-upd="download"]')?.textContent.includes("Try again"), "no Try again");
    reset(); checkAway(); kiri.on({ type: "updatecancelled" });
    ok(!up(), "cancelled: the screen stayed");
  });
  t("Settings › About: Update first after two weeks away saves updateAway, under Check automatically", () => {
    reset(); prefs.updateAuto = true; prefs.updateAway = undefined; prefs.tab = "about"; show("settings");
    const row = () => document.querySelector("[data-updaway]")?.closest(".pref");
    ok(row(), "no row");
    eq(row().querySelector(".t").textContent, "Update first after two weeks away", "title");
    eq(row().querySelector('[data-updaway="1"]').getAttribute("aria-pressed"), "true", "on when never set");
    ok(row().previousElementSibling?.querySelector("[data-updauto]"), "not under Check for updates automatically");
    row().querySelector('[data-updaway="0"]').click();
    eq(sent.filter((m) => m.type === "setpref").map((m) => [m.name, m.value]), [["updateAway", false]], "saved");
    eq(row().querySelector(".d").textContent, "Off: Kiri offers the update on its card and waits for you to download it.", "off line");
    row().querySelector('[data-updaway="1"]').click();
    eq(sent.filter((m) => m.type === "setpref").pop()?.value, true, "saved on");
    eq(row().querySelector(".d").textContent, "On: when Kiri hasn't been opened for 14 days, it downloads the newest version as it opens. It still asks before it restarts.", "on line");
    // Only while Kiri checks by itself, and only where it updates itself.
    prefs.updateAuto = false; render();
    eq(row(), undefined, "with Check for updates automatically off");
    prefs.updateAuto = true; kiri.on({ type: "updatestate", state: "test", current: "0.3.0-dev.4", checked: Date.now() });
    eq(row(), undefined, "a test build");
    kiri.on({ type: "updatestate", state: "package", current: "0.3.0", checked: Date.now() });
    eq(row(), undefined, "a package install");
    kiri.on({ type: "updatestate", state: "uptodate", current: "0.3.0", checked: Date.now() });
    ok(row(), "back when up to date");
    show("containers");
  });
  report(R);
}
