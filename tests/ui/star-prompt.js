// parity: macos windows linux
// The ask for a star on GitHub: counted use goes to the app (star.rs decides when), the card waits for the
// window in front, idle time and nothing else on screen; Star stars in the app with gh (Starring…, then thanks
// in place with confetti on a worker-less canvas), else opens GitHub; Dismiss, × and Escape never ask again;
// another card arriving sends it away unanswered; reduced motion draws no confetti.
(async () => {
const R = [];
const t = async (name, fn) => { try { await fn(); R.push("PASS " + name); } catch (e) { R.push("FAIL " + name + ": " + e.message); } };
const eq = (a, b, m) => { if (JSON.stringify(a) !== JSON.stringify(b)) throw new Error(m + ": got " + JSON.stringify(a) + " want " + JSON.stringify(b)); };
const wait = (ms) => new Promise((r) => setTimeout(r, ms));
const card = () => document.querySelector(".starask:not(.leaving)");
const said = (action) => sent.filter((m) => m.type === "star" && m.action === action).length;
const opened = () => sent.filter((m) => m.type === "open" && m.name === "https://github.com/libracoder/kiri").length;
const text = () => card() && [...card().querySelectorAll("b, p, .acts .btn")].map((el) => el.textContent.trim()).join(" ");
let focused = true;
document.hasFocus = () => focused;
STAR_IDLE = 20; STAR_POLL = 15; STAR_THANKS = 60;
// Counting confetti and workers: none may be made, the policy forbids them.
let workers = 0, made = [];
// A fresh run of the ask (each scenario), as after the app starts again: no card, no confetti left over.
const fresh = () => {
  document.querySelectorAll(".starask, canvas.starconf").forEach((el) => el.remove());
  star.watch?.disconnect(); clearTimeout(star.idle);
  Object.assign(star, { ask: null, gh: false, el: null, state: "", watch: null, answered: false });
  sent.length = 0; made = [];
};
const canvases = () => document.querySelectorAll("canvas.starconf").length;
// Asked, and up after the idle time.
const up = async (gh) => { kiri.on({ type: "star", ask: true, gh }); await wait(45); if (!card()) throw new Error("no card"); };
window.Worker = class { constructor() { workers++; throw new Error("no workers"); } };
const create = confetti.create;
confetti.create = (cv, opts) => { made.push(opts); return create(cv, opts); };

await t("nothing else is on screen at the start (the fixture's window)", () => eq(starBusy(), false, "busy"));
await t("use is counted once the settings are in, and each container that starts", () => {
  eq(said("use"), 0, "before prefs");
  kiri.on({ type: "prefs", prefs: {} });
  eq(said("use"), 1, "use when the settings came");
  kiri.on({ type: "prefs", prefs: {} });
  eq(said("use"), 1, "once");
  ui.containers.push({ Id: "n1", Names: ["/new1"], Image: "x", State: "running", Labels: {} }, { Id: "n2", Names: ["/new2"], Image: "x", State: "running", Labels: {} });
  starCheck();
  eq(said("start"), 2, "two new containers running");
  starCheck();
  eq(said("start"), 2, "the same ones again don't count");
  eq(card(), null, "the page never decides to ask by itself");
});
await t("asked: waits for the idle time, then the card", async () => {
  fresh();
  kiri.on({ type: "star", ask: true, gh: true });
  eq(card(), null, "not at once");
  await wait(45);
  if (!card()) throw new Error("no card");
  eq(text(), "Enjoying Kiri? Give us a star on GitHub to let us know! Star on GitHub Dismiss", "words");
  const [go, no] = card().querySelectorAll(".acts .btn");
  eq([go.className, no.className], ["btn primary", "btn ghost"], "the window's own buttons, normal size");
  eq(getComputedStyle(go).height, "32px", "normal height");
  eq(go.querySelector("svg"), null, "no icon with gh");
  eq(!!card().querySelector(".tclose"), true, "a close button");
  eq(getComputedStyle(card().querySelector(".badge")).color, "rgb(255, 212, 59)", "the gold star");
  R.push("ITEM card: " + text());
});
await t("Star with gh: Starring…, then thanks in place with confetti, then it goes", async () => {
  fresh();
  await up(true);
  card().querySelector("[data-star]").click();
  eq(said("star"), 1, "the app stars");
  const go = card().querySelector(".acts .btn");
  eq([go.disabled, !!go.querySelector(".spin"), go.textContent.trim()], [true, true, "Starring…"], "spinner");
  const same = card();
  kiri.on({ type: "star", starred: true });
  eq(card(), same, "the same card turns");
  eq(text(), "Thanks for the star! It really helps Kiri grow.", "thanks");
  eq(card().classList.contains("done"), true, "the star pops");
  eq(card().querySelector(".acts"), null, "no buttons");
  eq(canvases(), 1, "one confetti canvas");
  eq(made.length, 1, "one burst");
  eq([made[0].useWorker, made[0].resize, made[0].disableForReducedMotion], [false, true, true], "options");
  eq(workers, 0, "no worker");
  eq([said("dismiss"), opened()], [0, 0], "nothing else");
  R.push("ITEM thanks: " + text());
  await wait(90);
  eq(card(), null, "gone after its time");
  kiri.on({ type: "star", ask: true, gh: true });
  await wait(45);
  eq(card(), null, "never again this run");
});
await t("no usable gh: the button opens GitHub (with its arrow), and says so", async () => {
  fresh();
  kiri.on({ type: "star", ask: true, gh: false });
  await wait(45);
  const go = card().querySelector("[data-star]");
  eq([go.textContent.trim(), !!go.querySelector("svg")], ["Star on GitHub", true], "button with the open-in-browser arrow");
  R.push("ITEM no gh: " + text());
  go.click();
  eq([opened(), said("dismiss"), said("star")], [1, 1, 0], "opened, never asked again, no in-app star");
  eq(text(), "Thanks! GitHub opened in your browser. Press Star there.", "words");
  eq([canvases(), made.length], [0, 0], "no confetti: nothing was starred yet");
  await wait(90);
  eq(card(), null, "gone");
});
await t("an in-app star that fails opens GitHub instead", async () => {
  fresh();
  kiri.on({ type: "star", ask: true, gh: true });
  await wait(45);
  card().querySelector("[data-star]").click();
  kiri.on({ type: "star", starred: false });
  eq(opened(), 1, "opened");
  eq(text(), "Thanks! GitHub opened in your browser. Press Star there.", "words");
  eq([canvases(), made.length], [0, 0], "no confetti");
});
await t("a card arriving once Star was pressed: the star and its thanks finish, confetti and all", async () => {
  fresh();
  await up(true);
  const same = card();
  card().querySelector("[data-star]").click();
  toast("ok", "Removed web");
  await wait(10);
  eq(card(), same, "stays while it stars");
  kiri.on({ type: "star", starred: true });
  eq([card(), text()], [same, "Thanks for the star! It really helps Kiri grow."], "thanks in place");
  eq([canvases(), made.length], [1, 1], "one confetti canvas");
  toast("ok", "Removed api");
  await wait(10);
  eq(card(), same, "the thanks keeps its time");
  eq([opened(), said("dismiss")], [0, 0], "no browser, nothing else");
  document.querySelectorAll("#toasts > *").forEach((el) => el.remove());
  await wait(90);
  eq(card(), null, "gone after its time");
});
await t("a dialog shown by a class while it asks: it goes, unanswered", async () => {
  fresh();
  const d = document.createElement("div");
  document.body.append(d);
  await up(true);
  d.className = "scrim";
  await wait(10);
  eq(card(), null, "made way");
  eq(said("dismiss"), 0, "not counted as dismissed");
  d.remove();
  await wait(70);
  eq(!!card(), true, "asks again once it has gone");
});
for (const [how, act] of [["Dismiss", () => card().querySelector(".acts .btn.ghost").click()], ["×", () => card().querySelector(".tclose").click()],
  ["Escape", () => document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }))]]) {
  await t(`${how}: gone, and never asked again`, async () => {
    fresh();
    kiri.on({ type: "star", ask: true, gh: true });
    await wait(45);
    act();
    eq(said("dismiss"), 1, "remembered");
    await wait(70);
    eq(card(), null, "gone");
    kiri.on({ type: "star", ask: true, gh: true });
    await wait(45);
    eq(card(), null, "not again");
  });
}
await t("reduced motion: thanks, but no confetti", async () => {
  fresh();
  document.querySelectorAll("canvas.starconf").forEach((c) => c.remove());
  made = [];
  const mm = window.matchMedia;
  window.matchMedia = (q) => ({ matches: /reduce/.test(q), media: q, addEventListener() {}, removeEventListener() {}, addListener() {}, removeListener() {} });
  try {
    kiri.on({ type: "star", ask: true, gh: true });
    await wait(45);
    card().querySelector("[data-star]").click();
    kiri.on({ type: "star", starred: true });
    eq(text(), "Thanks for the star! It really helps Kiri grow.", "thanks");
    eq([!!document.querySelector("canvas.starconf"), made.length], [false, 0], "no canvas, no burst");
  } finally { window.matchMedia = mm; }
});
await t("not in front: waits for focus", async () => {
  fresh();
  focused = false;
  kiri.on({ type: "star", ask: true, gh: true });
  await wait(50);
  eq(card(), null, "not while another app is in front");
  focused = true;
  window.dispatchEvent(new Event("focus"));
  await wait(45);
  eq(!!card(), true, "after focus and the idle time");
});
await t("the update card up: no prompt", async () => {
  fresh();
  kiri.on({ type: "update", release: { version: "9.9.0", notes: "" }, current: "0.3.0", manual: false });
  if (!document.querySelector("#updcard > *")) throw new Error("no update card in the test");
  kiri.on({ type: "star", ask: true, gh: true });
  await wait(70);
  eq(card(), null, "waits behind the update card");
  document.querySelector("#updcard").innerHTML = "";
  await wait(60);
  eq(!!card(), true, "asks once it has gone");
});
await t("a toast up: waits, and asks once it has gone", async () => {
  fresh();
  toast("ok", "Removed web");
  kiri.on({ type: "star", ask: true, gh: true });
  await wait(60);
  eq(card(), null, "waits for the toast");
  document.querySelectorAll("#toasts > *").forEach((el) => el.remove());
  await wait(60);
  eq(!!card(), true, "then asks");
});
await t("a toast arriving while it asks: it goes, unanswered, and comes back after", async () => {
  fresh();
  kiri.on({ type: "star", ask: true, gh: true });
  await wait(45);
  if (!card()) throw new Error("no card");
  toast("error", "Couldn't start api");
  await wait(10);
  eq(card(), null, "made way for the toast");
  eq(said("dismiss"), 0, "not counted as dismissed");
  document.querySelectorAll("#toasts > *").forEach((el) => el.remove());
  await wait(70);
  eq(!!card(), true, "asks again once the toast has gone");
});
await t("a dialog or a menu counts as something on screen too", () => {
  const d = document.createElement("div"); d.className = "scrim"; document.body.append(d);
  eq(starBusy(), true, "dialog");
  d.remove();
  eq(starBusy(), false, "gone");
});
await t("the test hook asks at once, without waiting for focus", async () => {
  fresh();
  focused = false;
  kiri.on({ type: "star", ask: true, gh: false, now: true });
  await wait(20);
  eq(!!card(), true, "now");
  focused = true;
});
report(R);
})();
