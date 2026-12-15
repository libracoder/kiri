// Log font size: 11px unless you choose a size in Settings -> Appearance.
kiri.on({ type: "status", version: "0.1.4", dev: true, app: "Kiri Dev", ours: "kiri-dev", context: "kiri-dev" });
const R = [];
const t = (name, fn) => { try { fn(); R.push("PASS " + name); } catch (e) { R.push("FAIL " + name + ": " + e.message); } };
const eq = (a, b, m) => { if (JSON.stringify(a) !== JSON.stringify(b)) throw new Error(m + ": got " + JSON.stringify(a) + " want " + JSON.stringify(b)); };
const probe = (cls) => { const el = document.createElement("div"); el.className = cls; document.body.append(el); const px = getComputedStyle(el).fontSize; el.remove(); return px; };
t("logs are small by default", () => eq([probe("console"), probe("dg-log")], ["11px", "11px"], "sizes"));
t("a size you choose applies to every log, and is saved", () => {
  prefs.tab = "appearance"; show("settings");
  sent.length = 0;
  const slider = document.querySelector("#pref-logsize");
  slider.value = "15";
  slider.dispatchEvent(new Event("input", { bubbles: true }));
  slider.dispatchEvent(new Event("change", { bubbles: true }));
  eq([probe("console"), probe("dg-log")], ["15px", "15px"], "sizes");
  eq(sent.filter((x) => x.type === "setpref").map((x) => [x.name, x.value]), [["logSize", 15]], "saved");
  eq(document.querySelector("#pref-logsize").value, "15", "slider value");
  eq(document.querySelector("#pref-logsize-v").textContent, "15px", "slider label");
});
t("interface font size slider scales text in px and saves", () => {
  prefs.tab = "appearance"; show("settings");
  sent.length = 0;
  const slider = document.querySelector("#pref-fontsize");
  slider.value = "14";
  slider.dispatchEvent(new Event("input", { bubbles: true }));
  slider.dispatchEvent(new Event("change", { bubbles: true }));
  eq(getComputedStyle(document.body).fontSize, "14px", "body font size");
  eq(sent.filter((x) => x.type === "setpref").map((x) => [x.name, x.value]), [["fontSize", 14]], "saved");
  eq(document.querySelector("#pref-fontsize-v").textContent, "14px", "slider label");
  slider.value = "12";
  slider.dispatchEvent(new Event("input", { bubbles: true }));
  slider.dispatchEvent(new Event("change", { bubbles: true }));
  eq(getComputedStyle(document.body).fontSize, "12px", "restored body font size");
});
t("zoom slider scales the window and saves", () => {
  prefs.tab = "appearance"; show("settings");
  sent.length = 0;
  const slider = document.querySelector("#pref-scale");
  slider.value = "2";
  slider.dispatchEvent(new Event("input", { bubbles: true }));
  slider.dispatchEvent(new Event("change", { bubbles: true }));
  eq(document.body.style.zoom, "1.1", "zoom");
  eq(sent.filter((x) => x.type === "setpref").map((x) => [x.name, x.value]), [["scale", 1.1]], "saved");
  eq(document.querySelector("#pref-scale-v").textContent, "110%", "slider label");
});
t("the terminal keeps its own size", () => eq(probe("term") && (() => { const w = document.createElement("div"); w.className = "term"; w.innerHTML = '<div class="console"></div>'; document.body.append(w); const px = getComputedStyle(w.firstChild).fontSize; w.remove(); return px; })(), "12px", "terminal"));
report(R);
