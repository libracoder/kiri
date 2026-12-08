// parity: macos windows linux
// "Kiri Forge is out": a small card one step under Builds in the sidebar. It
// waits for the prefs, opens the Forge page, shrinks to one line and then
// steps aside where the sidebar is short, is its badge alone in the collapsed
// sidebar, and stays closed for good once its × is pressed.
const R = [];
const t = (name, fn) => { try { fn(); R.push("PASS " + name); } catch (e) { R.push("FAIL " + name + ": " + e.message); } };
const eq = (a, b, m) => { if (JSON.stringify(a) !== JSON.stringify(b)) throw new Error(m + ": got " + JSON.stringify(a) + " want " + JSON.stringify(b)); };
const click = (el) => el.dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true }));
const card = document.getElementById("forgeout"), side = card.parentElement;
const seen = (el) => !!el && getComputedStyle(el).display !== "none" && el.getClientRects().length > 0;
const opened = () => sent.filter((m) => m.type === "updatenotes").map((m) => m.name);
const URL_ = "https://runkiri.com/forge/";

t("nothing shows before the prefs arrive, so a closed card never flashes", () => {
  prefsIn = false; forgeOut.drawn = ""; render();
  eq(card.hidden, true, "hidden");
  eq(card.innerHTML, "", "empty");
});
t("with the prefs it sits one step under Builds, and says what is new", () => {
  kiri.on({ type: "prefs", prefs: {} });
  eq(seen(card), true, "shown");
  eq(card.previousElementSibling.querySelector("button:last-child").dataset.view, "builds", "right after the list that ends with Builds");
  eq(card.querySelector(".tx b").textContent, "Kiri Forge is out", "title");
  eq(card.querySelector(".tx small").textContent, "Now in kiri build", "second line");
  eq(card.querySelector(".tx small code").textContent, "kiri build", "the command is code");
  eq(card.querySelector(".more").textContent, "Read more ↗", "link");
  eq(card.classList.contains("slim") || card.classList.contains("out"), false, "whole card in a tall sidebar");
});
// What each system must offer alike: the card, its link and its close button.
for (const [sel, name] of [[".tx b", "title"], [".more", "Read more"], [".close", "close"], [".ic", "badge"]]) if (seen(card.querySelector(sel))) R.push("ITEM sidebar Forge card: " + name);
t("it stays on every page, not only Builds", () => {
  for (const v of ["containers", "images", "builds", "settings"]) { show(v); eq(seen(card), true, v); }
  show("containers");
});
t("Read more opens the Forge page, an address the app allows", () => {
  sent.length = 0;
  click(card.querySelector(".more"));
  eq(opened(), [URL_], "sent");
  eq(NOTES_URL.test(URL_), true, "allowed");
});
t("a sidebar too short for it shows one line, and its title opens the page", () => {
  side.style.alignSelf = "start"; side.style.height = "100px";
  card.classList.remove("slim", "out");
  const whole = side.scrollHeight;
  side.style.height = whole + "px"; fitForgeOut();
  eq(card.className, "forgeout", "fits exactly: the whole card");
  side.style.height = whole - 10 + "px"; fitForgeOut();
  eq(card.classList.contains("slim"), true, "one line");
  eq([seen(card.querySelector(".tx b")), seen(card.querySelector(".tx small")), seen(card.querySelector(".more")), seen(card.querySelector(".close"))], [true, false, false, true], "title and × only");
  eq(side.scrollHeight <= side.clientHeight + 1, true, "and the sidebar fits again");
  sent.length = 0;
  click(card.querySelector(".tx b"));
  eq(opened(), [URL_], "the title is the link now");
});
t("pressing the one-line title does not drag or zoom the window", () => {
  side.style.alignSelf = "start"; side.style.height = "100px";
  card.classList.remove("slim", "out");
  const whole = side.scrollHeight;
  side.style.height = whole - 10 + "px"; fitForgeOut();
  try {
    eq(card.classList.contains("slim"), true, "one line");
    const tx = document.querySelector(".forgeout.slim .tx");
    sent.length = 0;
    tx.dispatchEvent(new MouseEvent("mousedown", { button: 0, detail: 1, bubbles: true, cancelable: true }));
    tx.querySelector("b").dispatchEvent(new MouseEvent("mousedown", { button: 0, detail: 1, bubbles: true, cancelable: true }));
    tx.dispatchEvent(new MouseEvent("dblclick", { button: 0, detail: 2, bubbles: true, cancelable: true }));
    eq(sent.some((m) => m.cmd === "drag"), false, "no window drag");
    eq(sent.some((m) => m.cmd === "zoom"), false, "no window zoom");
  } finally {
    side.style.height = ""; side.style.alignSelf = ""; fitForgeOut();
  }
});
t("one too short even for that leaves it out, and it comes back with the room", () => {
  side.style.height = "100px"; card.className = "forgeout slim";
  const oneLine = side.scrollHeight;
  side.style.height = oneLine + "px"; fitForgeOut();
  eq(card.classList.contains("slim"), true, "fits exactly: still one line");
  side.style.height = oneLine - 10 + "px"; fitForgeOut();
  eq(card.classList.contains("out"), true, "out");
  eq(seen(card), false, "not drawn");
  side.style.height = ""; side.style.alignSelf = ""; fitForgeOut();
  eq(card.className, "forgeout", "whole again");
  eq(seen(card.querySelector(".more")), true, "with its link");
});
t("the collapsed sidebar shows the badge alone, and it opens the page", () => {
  setRail(true); fitForgeOut();
  eq([seen(card.querySelector(".ic")), seen(card.querySelector(".tx")), seen(card.querySelector(".close"))], [true, false, false], "badge only");
  eq(card.querySelector(".ic").title, "Kiri Forge is out", "named on hover");
  sent.length = 0;
  click(card.querySelector(".ic"));
  eq(opened(), [URL_], "sent");
  setRail(false); fitForgeOut();
});
t("an async language fetch updates the card once kiriWords arrives", () => {
  hostHold = true;
  try {
    setPref("lang", "de");
    eq(card.querySelector(".tx b").textContent, "Kiri Forge is out", "stays English while waiting for words");
    hostHold = false;
    hostFlush();
    eq(card.querySelector(".tx b").textContent, "Kiri Forge ist da", "German title after kiriWords");
    eq(card.querySelector(".more").textContent, "Mehr erfahren ↗", "German link after kiriWords");
  } finally {
    hostHold = false;
    hostFlush();
    setPref("lang", "en");
  }
});
t("it speaks the window's language", () => {
  setPref("lang", "de");
  eq(card.querySelector(".tx b").textContent, "Kiri Forge ist da", "German title");
  eq(card.querySelector(".more").textContent, "Mehr erfahren ↗", "German link");
  setPref("lang", "en");
  eq(card.querySelector(".tx b").textContent, "Kiri Forge is out", "and back");
});
t("× closes it for good: saved, gone, and said", () => {
  sent.length = 0;
  click(card.querySelector(".close"));
  eq(sent.filter((m) => m.type === "setpref" && m.name === "forgeOutClosed").map((m) => m.value), [true], "saved");
  eq(seen(card), false, "gone");
  eq([...document.querySelectorAll(".toast")].some((x) => x.textContent.includes("Forge stays in Settings → Builds")), true, "says where Forge is");
});
t("a window that opens with it closed never draws it", () => {
  forgeOut.drawn = "";
  kiri.on({ type: "prefs", prefs: { forgeOutClosed: true } });
  eq(card.hidden, true, "hidden");
  eq(card.innerHTML, "", "empty");
});
report(R);
