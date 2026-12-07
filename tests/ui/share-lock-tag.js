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
const down = (el) => el.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true, cancelable: true }));
const up = (el) => el.dispatchEvent(new PointerEvent("pointerup", { bubbles: true, cancelable: true }));
const tapOut = (el) => { down(el); up(el); };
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

t("unticking turns the password off once confirmed, and the panel stays open", () => {
  sent.length = 0;
  tick(false);
  eq(locks(), [["1", null]], "asks the app to drop the password");
  eq([sh.pass.get(1), sh.kept.has(1)], [CODE, false], "does not drop sh.pass before confirmation");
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
  eq([sh.pass.has(1), sh.kept.get(1)], [false, CODE], "waits for confirmation before moving sh.kept back to sh.pass");
  kiri.on({ type: "share", id: 1, protected: true });
  eq([pop().querySelector("[data-ppw]").checked, pop().querySelector("[data-ppwval]").value], [true, CODE], "ticked, same passcode shown");
  eq(pop().querySelector("p").textContent, "The same passcode as before is on again. Press the arrows for a new one.", "says it is the same one");
  eq(tag(1).textContent.trim(), "Password protected", "the tag is back");
});
t("the arrows set a new passcode once confirmed, and Copy copies it", () => {
  sent.length = 0;
  click(pop().querySelector("[data-ppwregen]"));
  const [[id, next]] = locks();
  eq([id, FORMAT.test(next), next !== CODE], ["1", true, true], "a new passcode goes to the app");
  eq([sh.pass.get(1), pop().querySelector("[data-ppwval]").value], [CODE, CODE], "does not mutate sh.pass or field before confirmation");
  eq(pop().querySelector("p").textContent, "The same passcode as before is on again. Press the arrows for a new one.", "does not claim new passcode before confirmation");
  kiri.on({ type: "share", id: 1, protected: true });
  eq(pop().querySelector("[data-ppwval]").value, next, "shown once confirmed");
  eq(pop().querySelector("p").textContent, "New passcode set. Visitors need it to open the link.", "says so once confirmed");
  eq(sh.pass.get(1), next, "remembered once confirmed");
  sent.length = 0;
  click(pop().querySelector("[data-ppwcopy]"));
  eq(sent.filter((m) => m.type === "copy").map((m) => m.name), [next], "copied");
});
t("Save sets a passcode you type once confirmed; an empty one is refused", () => {
  const inp = pop().querySelector("[data-ppwval]");
  const prev = sh.pass.get(1);
  inp.value = "ada:s3cret"; inp.dispatchEvent(new Event("input", { bubbles: true }));
  sent.length = 0;
  key(inp, "Enter");
  eq(locks(), [["1", "ada:s3cret"]], "Enter saves");
  eq(sh.pass.get(1), prev, "not saved in sh.pass before confirmation");
  kiri.on({ type: "share", id: 1, protected: true });
  eq(sh.pass.get(1), "ada:s3cret", "remembered once confirmed");
  eq(pop().querySelector("p").textContent, "New passcode set. Visitors need it to open the link.", "says so once confirmed");
  inp.value = ""; inp.dispatchEvent(new Event("input", { bubbles: true }));
  eq(pop().querySelector("[data-ppwcopy]").disabled, true, "nothing to copy");
  sent.length = 0;
  click(pop().querySelector("[data-ppwset]"));
  eq(locks(), [], "nothing sent");
  eq([...document.querySelectorAll(".toast")].some((x) => x.textContent.includes("Enter a passcode")), true, "says why");
});
t("Escape closes the panel and gives the tag the keys; pointerdown elsewhere closes it too", () => {
  key(pop().querySelector("[data-ppw]"), "Escape");
  eq([pop(), document.activeElement === tag(1), tag(1).getAttribute("aria-expanded")], [null, true, "false"], "closed, focus on the tag");
  click(tag(1)); eq(seen(pop()), true, "open again");
  tapOut(document.querySelector(".sh-intro"));
  eq(pop(), null, "closed by a pointerdown elsewhere");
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
  tapOut(document.querySelector(".sh-intro"));
});
t("a protected link whose passcode this window never had shows an empty field", () => {
  kiri.on({ type: "share", id: 1, protected: true }); sh.pass.delete(1); sh.kept.delete(1);
  click(tag(1));
  eq([pop().querySelector("[data-ppwval]").value, pop().querySelector("[data-ppwval]").placeholder, pop().querySelector("[data-ppwcopy]").disabled], ["", "Enter new passcode or user:password", true], "empty, Copy off");
  tapOut(document.querySelector(".sh-intro"));
  sh.pass.set(1, CODE);
});
t("backend rejection or no share event reverts checkbox and preserves sh.pass", () => {
  click(tag(1));
  tick(false);
  eq([sh.pass.get(1), sh.kept.has(1), sh.pendingLock.has(1)], [CODE, false, true], "pending before backend answers");
  renderShare();
  eq([pop().querySelector("[data-ppw]").checked, sh.pass.get(1), sh.kept.has(1), sh.pendingLock.has(1)], [false, CODE, false, true], "intermediate renderShare keeps pendingLock and checkbox intact");
  kiri.on({ type: "notice", kind: "error", text: "rejected" });
  eq([pop().querySelector("[data-ppw]").checked, sh.pass.get(1), sh.kept.has(1), sh.pendingLock.size], [true, CODE, false, 0], "error notice calls shLockRevert, reverts checkbox, and keeps sh.pass");
  tick(false);
  kiri.on({ type: "share", id: 1, protected: true });
  eq([pop().querySelector("[data-ppw]").checked, sh.pass.get(1), sh.kept.has(1), sh.pendingLock.size], [true, CODE, false, 0], "mismatching share event reverts checkbox and clears pendingLock");
  click(pop().querySelector("[data-ppwregen]"));
  kiri.on({ type: "notice", kind: "error", text: "rejected" });
  eq([pop().querySelector("[data-ppwval]").value, sh.pass.get(1), sh.pendingLock.size], [CODE, CODE, 0], "error notice on regen leaves field and sh.pass intact");
  tapOut(document.querySelector(".sh-intro"));
  shModal(1);
  const mChk = document.querySelector("#sh-modal [data-mpw]");
  mChk.checked = false;
  mChk.dispatchEvent(new Event("change", { bubbles: true }));
  eq([mChk.closest(".sh-pw").classList.contains("on"), sh.pass.get(1)], [true, CODE], "#sh-modal does not toggle .on or drop sh.pass prematurely");
  kiri.on({ type: "notice", kind: "error", text: "rejected" });
  eq([mChk.checked, mChk.closest(".sh-pw").classList.contains("on"), sh.pass.get(1), sh.pendingLock.size], [true, true, CODE, 0], "error notice reverts #sh-modal checkbox and .on class");
  click(document.querySelector("#sh-modal [data-mpwregen]"));
  eq([document.querySelector("#sh-modal [data-mpwval]").value, sh.pass.get(1), sh.pendingLock.has(1)], [CODE, CODE, true], "#sh-modal regen waits for confirmation");
  kiri.on({ type: "notice", kind: "error", text: "rejected" });
  eq([document.querySelector("#sh-modal [data-mpwval]").value, sh.pass.get(1), sh.pendingLock.size], [CODE, CODE, 0], "error notice on #sh-modal regen keeps old passcode");
  click(document.querySelector("#sh-modal [data-mpwregen]"));
  const mGen = sent.filter((m) => m.type === "sharelock").pop().value;
  kiri.on({ type: "share", id: 1, protected: true });
  eq([document.querySelector("#sh-modal [data-mpwval]").value, sh.pass.get(1), sh.pendingLock.size], [mGen, mGen, 0], "#sh-modal regen updates input and sh.pass on confirmation");
  const mInp = document.querySelector("#sh-modal [data-mpwval]");
  mInp.value = "temp-modal-code";
  mInp.dispatchEvent(new Event("input", { bubbles: true }));
  click(document.querySelector("#sh-modal [data-mpwset]"));
  eq([sh.pass.get(1), sh.pendingLock.has(1)], [mGen, true], "#sh-modal Save waits for confirmation");
  kiri.on({ type: "notice", kind: "error", text: "rejected" });
  eq([document.querySelector("#sh-modal [data-mpwval]").value, sh.pass.get(1), sh.pendingLock.size], [mGen, mGen, 0], "error notice on #sh-modal Save reverts input and keeps sh.pass");
  document.querySelector("#sh-modal [data-mpwval]").value = CODE;
  document.querySelector("#sh-modal [data-mpwval]").dispatchEvent(new Event("input", { bubbles: true }));
  click(document.querySelector("#sh-modal [data-mpwset]"));
  kiri.on({ type: "share", id: 1, protected: true });
  eq([document.querySelector("#sh-modal [data-mpwval]").value, sh.pass.get(1)], [CODE, CODE], "#sh-modal Save commits on confirmation");
  document.getElementById("sh-modal")?.remove();
});
t("shPwPlace aligns under the tag at zoom 1.25", () => {
  try {
    document.body.style.zoom = "1.25";
    click(tag(1));
    const r = tag(1).getBoundingClientRect(), pr = pop().getBoundingClientRect();
    eq(seen(pop()), true, "open under zoom");
    eq(Math.abs(pr.left - Math.max(8, Math.min(innerWidth - pr.width - 8, r.left))) <= 2, true, "horizontal alignment at zoom 1.25");
    eq(pr.top >= r.bottom && pr.top - r.bottom <= 10, true, "placed just under tag at zoom 1.25");
  } finally {
    document.body.style.zoom = "";
    shPwClose();
  }
});
t("shPwSync closes the panel when the anchor is inside [hidden]", () => {
  click(tag(1));
  eq(seen(pop()), true, "open on list");
  document.getElementById("content").hidden = true;
  shPwSync();
  eq(pop(), null, "closed when anchor is hidden");
  document.getElementById("content").hidden = false;
  renderShare();
});
t("Escape closes when focus is outside #sh-pwpop, and drag-selecting inside [data-ppwval] does not close it", () => {
  click(tag(1));
  tag(2).focus();
  key(document.activeElement, "Escape");
  eq([pop(), document.activeElement === tag(1)], [null, true], "Escape closes panel with outside focus and returns focus to tag");
  click(tag(1));
  const inp = pop().querySelector("[data-ppwval]");
  down(inp);
  up(document.querySelector(".sh-intro"));
  click(document.querySelector(".sh-intro"));
  eq(seen(pop()), true, "releasing outside after pointerdown inside [data-ppwval] keeps panel open");
  tapOut(document.querySelector(".sh-intro"));
  eq(pop(), null, "pointerdown outside closes panel");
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
  click(document.getElementById("nav-back"));
  click(tag(1));
  eq(seen(pop()), true, "panel open on list before Forward");
  click(document.getElementById("nav-fwd"));
  eq([sh.open, pop()], [1, null], "navGo Forward to the link's page closes the list panel");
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
t("sh.kept is cleared on sign-out, intentional link stop, and resume", () => {
  kiri.on({ type: "share", id: 5, protected: true });
  sh.pass.set(5, CODE);
  click(tag(5));
  tick(false);
  kiri.on({ type: "share", id: 5, protected: false });
  eq(sh.kept.get(5), CODE, "kept after untick");
  tapOut(document.querySelector(".sh-intro"));
  kiri.on({ type: "share", id: 5, state: "ended" });
  eq([sh.pass.has(5), sh.kept.has(5)], [false, false], "intentional stop clears pass and kept");

  kiri.on({ type: "share", id: 6, source: "web6", target: "web6 (localhost:8086)", state: "live", url: "https://web6.runkiri.cloud", protected: true });
  sh.pass.set(6, CODE);
  renderShare();
  click(tag(6));
  tick(false);
  kiri.on({ type: "share", id: 6, protected: false });
  eq(sh.kept.get(6), CODE, "kept before pause and resume");
  tapOut(document.querySelector(".sh-intro"));
  click(document.querySelector('[data-shpause="6"]'));
  kiri.on({ type: "share", id: 6, state: "ended" });
  click(document.querySelector('[data-shresume="6"]'));
  kiri.on({ type: "share", id: 7, source: "web6", target: "web6 (localhost:8086)", state: "connecting", protected: false });
  eq([sh.pass.has(6), sh.kept.has(6)], [false, false], "resume clears old link pass and kept");
  kiri.on({ type: "share", id: 7, state: "live", url: "https://web6.runkiri.cloud", protected: true });
  sh.pass.set(7, CODE);
  renderShare();
  click(tag(7));
  tick(false);
  kiri.on({ type: "share", id: 7, protected: false });
  eq(sh.kept.get(7), CODE, "kept before sign-out");
  tapOut(document.querySelector(".sh-intro"));
  kiri.on({ type: "shareaccount", signedIn: false });
  eq([sh.pass.size, sh.kept.size, sh.pendingLock.size], [0, 0, 0], "sign-out clears pass, kept, and pendingLock");
});
report(R);
