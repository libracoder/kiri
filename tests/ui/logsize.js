// Interface, monospace, and log font size steppers plus zoom dropdown in Settings -> Appearance.
kiri.on({ type: "status", version: "0.1.4", dev: true, app: "Kiri Dev", ours: "kiri-dev", context: "kiri-dev" });
const R = [];
const t = (name, fn) => { try { fn(); R.push("PASS " + name); } catch (e) { R.push("FAIL " + name + ": " + e.message); } };
const eq = (a, b, m) => { if (JSON.stringify(a) !== JSON.stringify(b)) throw new Error(m + ": got " + JSON.stringify(a) + " want " + JSON.stringify(b)); };
const probe = (cls) => { const el = document.createElement("div"); el.className = cls; document.body.append(el); const px = getComputedStyle(el).fontSize; el.remove(); return px; };
const step = (id, dir, n = 1) => { for (let i = 0; i < n; i++) document.querySelector(`#${id} button[data-step-by="${dir}"]`).click(); };
const valOf = (id) => document.querySelector(`#${id} .step-v`)?.textContent;

t("logs are small by default", () => eq([probe("console"), probe("dg-log")], ["11px", "11px"], "sizes"));

t("appearance lists interface font + size, monospace font + size, then log size", () => {
  prefs.tab = "appearance"; show("settings"); ssScan();
  const titles = [...document.querySelectorAll(".settings .pref > .t")].map((el) => el.textContent.trim());
  const idx = (s) => titles.indexOf(s);
  eq(
    [idx("Interface font"), idx("Interface font size"), idx("Monospace font"), idx("Monospace font size"), idx("Log font size")],
    [idx("Interface font"), idx("Interface font") + 1, idx("Interface font") + 2, idx("Interface font") + 3, idx("Interface font") + 4],
    "appearance font row order"
  );
  if (idx("Zoom") < 0) throw new Error("Zoom row missing from Appearance");
  for (const id of ["pref-fontsize", "pref-monosize", "pref-logsize"]) {
    const el = document.querySelector(`#${id}`);
    eq(el.classList.contains("step"), true, `${id} is stepper`);
    eq(el.tagName, "DIV", `${id} is not select`);
  }
});

t("interface font size stepper scales text down to 6px and saves", () => {
  prefs.tab = "appearance"; show("settings"); ssScan();
  sent.length = 0;
  eq(valOf("pref-fontsize"), "12px", "initial label");
  step("pref-fontsize", 1, 2);
  eq(valOf("pref-fontsize"), "14px", "stepped up label");
  eq(getComputedStyle(document.body).fontSize, "14px", "body font size");
  eq(sent.filter((x) => x.type === "setpref").map((x) => [x.name, x.value]), [["fontSize", 13], ["fontSize", 14]], "saved up");
  eq(document.activeElement, document.querySelector('#pref-fontsize button[data-step-by="1"]'), "focus kept on plus");

  sent.length = 0;
  step("pref-fontsize", -1, 8);
  eq(valOf("pref-fontsize"), "6px", "min label");
  eq(getComputedStyle(document.body).fontSize, "6px", "min body font size");
  eq(getComputedStyle(document.documentElement).getPropertyValue("--fs-small").trim(), "5px", "small scale follows 6px");
  eq(document.querySelector('#pref-fontsize button[data-step-by="-1"]').disabled, true, "minus disabled at 6px");
  eq(document.activeElement, document.querySelector('#pref-fontsize button[data-step-by="1"]'), "focus moves to plus at min");

  step("pref-fontsize", 1, 6);
  eq(valOf("pref-fontsize"), "12px", "restored label");
  eq(getComputedStyle(document.body).fontSize, "12px", "restored body font size");
});

t("monospace font size stepper starts at 11.5px, steps to 6px, and applies to mono text", () => {
  prefs.tab = "appearance"; show("settings"); ssScan();
  sent.length = 0;
  eq(valOf("pref-monosize"), "11.5px", "default mono label");
  eq(probe("mono"), "11.5px", "default mono computed size");

  step("pref-monosize", 1, 2);
  eq(valOf("pref-monosize"), "13px", "stepped up from 11.5 to 12 then 13");
  eq(probe("mono"), "13px", "mono computed size");
  eq(getComputedStyle(document.querySelector(".preview .p-mono")).fontSize, "13px", "preview mono size");
  eq(sent.filter((x) => x.type === "setpref").map((x) => [x.name, x.value]), [["monoSize", 12], ["monoSize", 13]], "saved monoSize");

  step("pref-monosize", -1, 7);
  eq(valOf("pref-monosize"), "6px", "min mono label");
  eq(probe("mono"), "6px", "min mono computed size");
  eq(document.querySelector('#pref-monosize button[data-step-by="-1"]').disabled, true, "mono minus disabled at 6px");

  // Changing interface font size does not overwrite an explicit monospace size.
  step("pref-fontsize", 1, 2);
  eq(probe("mono"), "6px", "mono stays at explicit size");
  step("pref-fontsize", -1, 2);

  // Restore default state for subsequent assertions.
  delete prefs.monoSize; applyPrefs(); render();
  eq(probe("mono"), "11.5px", "restored mono size");
});

t("log font size stepper applies to every log down to 6px and saves", () => {
  prefs.tab = "appearance"; show("settings"); ssScan();
  sent.length = 0;
  eq(valOf("pref-logsize"), "11px", "initial log label");
  step("pref-logsize", 1, 4);
  eq([probe("console"), probe("dg-log")], ["15px", "15px"], "sizes up");
  eq(valOf("pref-logsize"), "15px", "label 15px");
  eq(sent.filter((x) => x.type === "setpref").slice(-1)[0].value, 15, "saved 15");

  step("pref-logsize", -1, 9);
  eq([probe("console"), probe("dg-log")], ["6px", "6px"], "sizes at 6px");
  eq(valOf("pref-logsize"), "6px", "label 6px");
  eq(document.querySelector('#pref-logsize button[data-step-by="-1"]').disabled, true, "log minus disabled at 6px");

  step("pref-logsize", 1, 5);
  eq(valOf("pref-logsize"), "11px", "restored log label");
});

t("zoom dropdown scales the window in 5% steps and saves", () => {
  prefs.tab = "appearance"; show("settings"); ssScan();
  sent.length = 0;
  const btn = document.querySelector("#pref-scale").ssb;
  btn.click();
  const pop = document.querySelector(".sspop.ss-num");
  eq(pop.querySelector(".ssrow.has-def bdi")?.textContent, "100%", "100% marked default");
  const pick105 = [...pop.querySelectorAll(".ssrow")].find((r) => r.querySelector("bdi")?.textContent === "105%");
  pick105.click();
  ssScan();
  eq(document.body.style.zoom, "1.05", "zoom");
  eq(sent.filter((x) => x.type === "setpref").map((x) => [x.name, x.value]), [["scale", 1.05]], "saved");
  eq(document.querySelector("#pref-scale").ssb.querySelector(".ssv").textContent, "105%", "button label");
});

t("the terminal keeps its own size", () => eq(probe("term") && (() => { const w = document.createElement("div"); w.className = "term"; w.innerHTML = '<div class="console"></div>'; document.body.append(w); const px = getComputedStyle(w.firstChild).fontSize; w.remove(); return px; })(), "12px", "terminal"));
report(R);
