// window: 760x480
// The update-first screen (update-away.js) fits the smallest window, 760x480, in every language,
// downloading and ready: nothing in it runs off the window, it needs no scrolling, and no button's
// words are cut off. In a language read right to left the arrow between the two versions points
// from the one you have to the new one, as the window reads.
const R = [];
const t = (name, fn) => { try { fn(); R.push("PASS " + name); } catch (e) { R.push("FAIL " + name + ": " + e.message); } };
const ALL = LANGS.map((l) => l[0]);
t("every language", () => { if (ALL.length < 38 || !ALL.includes("ar")) throw new Error(ALL.length + " languages"); });
kiri.on({ type: "status", version: "0.2.2", app: "Kiri", ours: "kiri", context: "kiri" });
const states = {
  downloading: () => { ui.upd = { phase: "downloading", gate: true, version: "0.3.0", current: "0.2.2", got: 31 * 1048576, total: 61 * 1048576, t0: Date.now() - 6000, g0: 0, hidden: false }; renderUpdate(); },
  ready: () => { ui.upd = { phase: "ready", gate: true, version: "0.3.0", current: "0.2.2", hidden: false }; renderUpdate(); },
};
const check = (where) => {
  const g = document.getElementById("updgate");
  if (g.hidden) throw new Error(where + ": no screen");
  const bad = [];
  // Solid as soon as it is drawn: an animation paused by body.away (an unfocused window) would leave it see-through.
  if (getComputedStyle(g).opacity !== "1") bad.push(`see-through (opacity ${getComputedStyle(g).opacity})`);
  const w = g.getBoundingClientRect();
  if (Math.round(w.width) !== innerWidth || Math.round(w.height) !== innerHeight) bad.push(`the screen is ${Math.round(w.width)}x${Math.round(w.height)}`);
  if (g.scrollHeight > g.clientHeight + 1 || g.scrollWidth > g.clientWidth + 1) bad.push(`it scrolls (${g.scrollWidth}x${g.scrollHeight})`);
  for (const el of g.querySelectorAll("*")) {
    const r = el.getBoundingClientRect();
    if (!r.width && !r.height) continue;
    if (r.left < -0.5 || r.top < -0.5 || r.right > innerWidth + 0.5 || r.bottom > innerHeight + 0.5) bad.push(`${el.tagName.toLowerCase()}.${el.className.baseVal ?? el.className} off the window`);
  }
  for (const b of g.querySelectorAll("button")) if (b.scrollWidth > b.clientWidth + 1) bad.push(`"${b.textContent.trim()}" cut off`);
  // From the version you have to the new one, the way the window reads.
  const [from, to] = [...g.querySelectorAll(".ver")].map((p) => p.getBoundingClientRect());
  const rtl = document.documentElement.dir === "rtl", flip = new DOMMatrix(getComputedStyle(g.querySelector(".arr")).transform).a;
  if (rtl ? !(to.right <= from.left && flip === -1) : !(to.left >= from.right && flip === 1)) bad.push(`the arrow points the wrong way (${rtl ? "right to left" : "left to right"})`);
  if (bad.length) throw new Error(`${where}: ${bad.join("; ")}`);
};
for (const lang of ALL) {
  t(`${lang}: the update-first screen fits 760x480`, () => {
    prefs.lang = lang; setLang(lang); setLang(lang);
    if (LANG !== lang) throw new Error("the window isn't in " + lang);
    for (const [name, set] of Object.entries(states)) { set(); check(name); }
  });
}
t("Arabic reads right to left", () => {
  prefs.lang = "ar"; setLang("ar"); setLang("ar");
  if (document.documentElement.dir !== "rtl") throw new Error("dir " + document.documentElement.dir);
  states.downloading(); check("Arabic");
});
ui.upd = null; renderUpdate();
report(R);
