// parity: macos windows linux
// Share: a live link's "Password protected" tag is a button, in its row and
// on its own page. It opens a panel under itself with the Require password
// box and the passcode. Unticking turns the password off and keeps the panel
// open; ticking again brings the same passcode back; the arrows set a new one.
// The link's page has no Back button: the title bar's arrow and Escape go
// back. Long request counts are short (22k).
const R = [];
const t = (name, fn) => { try { fn(); R.push("PASS " + name); } catch (e) { R.push("FAIL " + name + ": " + e.message); } };
const eq = (a, b, m) => { if (JSON.stringify(a) !== JSON.stringify(b)) throw new Error(m + ": got " + JSON.stringify(a) + " want " + JSON.stringify(b)); };
const click = (el) => el.dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true }));
const key = (el, k) => el.dispatchEvent(new KeyboardEvent("keydown", { key: k, bubbles: true, cancelable: true }));
const seen = (el) => !!el && getComputedStyle(el).display !== "none" && el.getClientRects().length > 0;
const tag = (id, at = "row") => document.querySelector(`[data-shpw="${id}"][data-at="${at}"]`);
const pop = () => document.getElementById("sh-pwpop");
const locks = () => sent.filter((m) => m.type === "sharelock").map((m) => [m.id, m.value]);
const tick = (on) => { const b = pop().querySelector("[data-ppw]"); b.checked = on; b.dispatchEvent(new Event("change", { bubbles: true })); };
const CODE = "k7mq-x2hd-9fpa", FORMAT = /^[a-z2-9]{4}-[a-z2-9]{4}-[a-z2-9]{4}$/;

// web (1) is live with a password this window knows; api (2) is live with none; postgres (3) is still connecting.
kiri.on({ type: "share", id: 1, protected: true });
sh.pass.set(1, CODE);
show("share");

t("a live link's tag is a button; one with no password says so; one not up yet has none", () => {
  eq([tag(1).tagName, tag(1).textContent.trim(), tag(1).classList.contains("off"), tag(1).getAttribute("aria-expanded")], ["BUTTON", "Password protected", false, "false"], "protected");
  eq([tag(2).tagName, tag(2).textContent.trim(), tag(2).classList.contains("off")], ["BUTTON", "No password", true], "no password");
  eq(tag(3), null, "connecting: no tag");
  eq([getComputedStyle(tag(1)).cursor, getComputedStyle(tag(2)).cursor], ["pointer", "pointer"], "hand pointer");
  eq(document.querySelector(".sh-row").textContent.includes(CODE), false, "the row never shows the passcode");
});
for (const [id, name] of [[1, "Password protected button"], [2, "No password button"]]) if (tag(id)) R.push("ITEM share tag: " + name);

t("the tag opens the panel under itself, with the box ticked and the passcode", () => {
  click(tag(1));
  const p = pop(), r = tag(1).getBoundingClientRect(), pr = p.getBoundingClientRect();
  eq(seen(p), true, "open");
  eq(pr.top >= r.bottom, true, "under the tag");
  eq([p.querySelector("[data-ppw]").checked, p.querySelector("[data-ppwval]").value, p.querySelector("[data-ppwcopy]").disabled], [true, CODE, false], "box and passcode");
  eq(tag(1).getAttribute("aria-expanded"), "true", "the tag says it is open");
  eq(sh.open, null, "pressing the tag does not open the link's page");
  eq(p.querySelector("p").textContent, "Visitors will need this passcode to open the link.", "says what it is for");
});
for (const [sel, name] of [["[data-ppw]", "Require password box"], ["[data-ppwregen]", "new passcode"], ["[data-ppwcopy]", "Copy"], ["[data-ppwset]", "Save"]]) if (seen(pop()?.querySelector(sel))) R.push("ITEM share tag panel: " + name);

t("unticking turns the password off at once, and the panel stays open", () => {
  sent.length = 0;
  tick(false);
  eq(locks(), [["1", null]], "asks the app to drop the password");
  kiri.on({ type: "share", id: 1, protected: false });
  eq(seen(pop()), true, "still open");
  eq([pop().querySelector("[data-ppw]").checked, !!pop().querySelector("[data-ppwval]")], [false, false], "box off, passcode row gone");
  eq(tag(1).textContent.trim(), "No password", "the tag says so");
  eq(pop().querySelector("p").textContent, "Anyone with this link can open it. Tick the box to bring the same passcode back.", "says how to get it back");
});
t("ticking again brings the same passcode back, under the box", () => {
  sent.length = 0;
  tick(true);
  eq(locks(), [["1", CODE]], "the same passcode goes to the app");
  kiri.on({ type: "share", id: 1, protected: true });
  eq([pop().querySelector("[data-ppw]").checked, pop().querySelector("[data-ppwval]").value], [true, CODE], "ticked, same passcode shown");
  eq(pop().querySelector("p").textContent, "The same passcode as before is on again. Press the arrows for a new one.", "says it is the same one");
  eq(tag(1).textContent.trim(), "Password protected", "the tag is back");
});
t("the arrows set a new passcode at once, and Copy copies it", () => {
  sent.length = 0;
  click(pop().querySelector("[data-ppwregen]"));
  const [[id, next]] = locks();
  eq([id, FORMAT.test(next), next !== CODE], ["1", true, true], "a new passcode goes to the app");
  eq(pop().querySelector("[data-ppwval]").value, next, "shown");
  eq(pop().querySelector("p").textContent, "New passcode set. Visitors need it to open the link.", "says so");
  kiri.on({ type: "share", id: 1, protected: true });
  eq(pop().querySelector("[data-ppwval]").value, next, "the app's answer does not wipe the field");
  sent.length = 0;
  click(pop().querySelector("[data-ppwcopy]"));
  eq(sent.filter((m) => m.type === "copy").map((m) => m.name), [next], "copied");
});
t("Save sets a passcode you type; an empty one is refused", () => {
  const inp = pop().querySelector("[data-ppwval]");
  inp.value = "ada:s3cret"; inp.dispatchEvent(new Event("input", { bubbles: true }));
  sent.length = 0;
  key(inp, "Enter");
  eq(locks(), [["1", "ada:s3cret"]], "Enter saves");
  eq(sh.pass.get(1), "ada:s3cret", "remembered");
  inp.value = ""; inp.dispatchEvent(new Event("input", { bubbles: true }));
  eq(pop().querySelector("[data-ppwcopy]").disabled, true, "nothing to copy");
  sent.length = 0;
  click(pop().querySelector("[data-ppwset]"));
  eq(locks(), [], "nothing sent");
  eq([...document.querySelectorAll(".toast")].some((x) => x.textContent.includes("Enter a passcode")), true, "says why");
});
t("Escape closes the panel and gives the tag the keys; a click elsewhere closes it too", () => {
  key(pop().querySelector("[data-ppw]"), "Escape");
  eq([pop(), document.activeElement === tag(1), tag(1).getAttribute("aria-expanded")], [null, true, "false"], "closed, focus on the tag");
  click(tag(1)); eq(seen(pop()), true, "open again");
  click(document.querySelector(".sh-intro"));
  eq(pop(), null, "closed by a click elsewhere");
  click(tag(1)); click(tag(1));
  eq(pop(), null, "the tag closes its own panel");
});
t("a link with no password: ticking makes a passcode", () => {
  click(tag(2));
  eq([pop().querySelector("[data-ppw]").checked, !!pop().querySelector("[data-ppwval]")], [false, false], "off");
  eq(pop().querySelector("p").textContent, "Anyone with this link can open it while Kiri is running.", "nothing to bring back");
  sent.length = 0;
  tick(true);
  const [[id, made]] = locks();
  eq([id, FORMAT.test(made)], ["2", true], "a generated passcode");
  kiri.on({ type: "share", id: 2, protected: true });
  eq(pop().querySelector("[data-ppwval]").value, made, "shown under the box");
  tick(false); kiri.on({ type: "share", id: 2, protected: false });
  click(document.querySelector(".sh-intro"));
});
t("a protected link whose passcode this window never had shows an empty field", () => {
  kiri.on({ type: "share", id: 1, protected: true }); sh.pass.delete(1); sh.kept.delete(1);
  click(tag(1));
  eq([pop().querySelector("[data-ppwval]").value, pop().querySelector("[data-ppwval]").placeholder, pop().querySelector("[data-ppwcopy]").disabled], ["", "Enter new passcode or user:password", true], "empty, Copy off");
  click(document.querySelector(".sh-intro"));
  sh.pass.set(1, CODE);
});
t("the link's own page has no Back button, and the same tag and panel", () => {
  click(document.querySelector('.sh-row[data-shrow="1"] .sh-main'));
  eq(sh.open, 1, "its page");
  eq(document.querySelector("#sh-pane [data-shclose], #sh-pane .sh-backbtn"), null, "no Back");
  eq(document.getElementById("sh-panewho").firstElementChild.className.includes("sh-dotst"), true, "the page starts with the link's name");
  click(tag(1, "page"));
  eq([seen(pop()), pop().querySelector("[data-ppwval]").value], [true, CODE], "panel with the passcode");
  key(pop().querySelector("[data-ppw]"), "Escape");
  eq([pop(), sh.open], [null, 1], "Escape closes the panel first, not the page");
});
if (!document.querySelector("#sh-pane [data-shclose], #sh-pane .sh-backbtn")) R.push("ITEM share page: no Back button");
if (tag(1, "page")) R.push("ITEM share page: Password protected button");
t("the title bar's arrows know a link's page: Back to the list, Forward to the page", () => {
  eq(document.getElementById("nav-back").disabled, false, "Back is on");
  click(document.getElementById("nav-back"));
  eq([ui.view, sh.open, !!document.getElementById("sh-pane")], ["share", null, false], "the list");
  click(document.getElementById("nav-fwd"));
  eq([ui.view, sh.open, !!document.getElementById("sh-pane")], ["share", 1, true], "the page again");
});
t("Escape on the page goes back to the list, but not from a field", () => {
  const q = document.getElementById("sh-q");
  q.focus(); key(q, "Escape");
  eq(sh.open, 1, "typing in Find: stays");
  q.blur(); key(document.body, "Escape");
  eq([sh.open, !!document.getElementById("sh-pane")], [null, false], "back to the list");
});
t("a paused link keeps a plain tag, and a link that ends closes its panel", () => {
  click(tag(1));
  eq(seen(pop()), true, "open");
  click(document.querySelector('[data-shpause="1"]'));
  eq(pop(), null, "pausing closes the panel");
  const plain = document.querySelector('.sh-row[data-shrow="1"] .sh-lock');
  eq([plain.tagName, plain.textContent.trim()], ["SPAN", "Password protected"], "a plain tag while paused");
  click(tag(2));
  kiri.on({ type: "share", id: 2, state: "ended" });
  eq(pop(), null, "ending closes the panel");
});
t("leaving Share closes the panel", () => {
  kiri.on({ type: "share", id: 5, source: "api", target: "api (localhost:3000)", state: "connecting" });
  kiri.on({ type: "share", id: 5, state: "live", url: "https://api-9zz1.runkiri.cloud" });
  document.getElementById("sh-modal")?.remove();
  show("share"); click(tag(5));
  eq(seen(pop()), true, "open");
  show("containers");
  eq(pop(), null, "closed");
  show("share");
});
t("long request counts are short, and never say more than there were", () => {
  eq([0, 7, 999, 1000, 1234, 9999, 22030, 999999, 1e6, 1250000, 22e6].map(shCount), ["0", "7", "999", "1k", "1.2k", "9.9k", "22k", "999k", "1M", "1.2M", "22M"], "shCount");
  sh.items.get(5).requests = 22030; renderShare();
  const n = document.querySelector('.sh-row[data-shrow="5"] .sh-traffic span');
  eq([n.textContent, n.title.replace(/\D/g, "")], ["22k requests", "22030"], "the row says 22k, and the whole number on hover");
  sh.items.get(5).requests = 1; renderShare();
  eq(document.querySelector('.sh-row[data-shrow="5"] .sh-traffic span').textContent, "1 request", "one is still one");
});
report(R);
