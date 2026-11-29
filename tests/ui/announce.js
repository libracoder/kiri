// parity: macos windows linux
// A release's announcement (the feed's `announce`): narrow is a poster on the
// What's new card, wide a sheet of its own; shown once after updating; only
// parts the window knows are drawn, and only checked pictures and addresses.
const R = [];
const t = (name, fn) => { try { fn(); R.push("PASS " + name); } catch (e) { R.push("FAIL " + name + ": " + e.message); } };
const eq = (a, b, m) => { if (JSON.stringify(a) !== JSON.stringify(b)) throw new Error(m + ": got " + JSON.stringify(a) + " want " + JSON.stringify(b)); };
const click = (el) => el.dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true }));
const q = (s) => document.querySelector(s);
const PIC = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==";
const blocks = (extra = []) => [
  { type: "image", data: PIC, alt: "Kiri Forge" },
  { type: "title", label: "New in Kiri 0.3.0", text: "Kiri Forge, now inside Kiri" },
  { type: "text", text: "Runs `kiri build` by default. <img src=x onerror=alert(1)>" },
  { type: "figures", items: [{ lead: "Up to", value: "23×", label: "First build" }, { lead: "Up to", value: "39×", label: "Nothing changed" }] },
  { type: "button", label: "View on GitHub", url: "https://github.com/libracoder/kiri-forge" },
  { type: "button", label: "Elsewhere", url: "https://github.com/libracoder/kiri/releases/../../../other/repo" },
  { type: "button", label: "Evil", url: "https://example.com/" },
  ...extra,
];
const release = (style, extra) => ({ version: "0.3.0", url: "u", sha256: "s", notes: "## Featured: Kiri Forge\n- In the notes too\n## New\n- **Storage you control.**", notes_url: "https://github.com/libracoder/kiri/releases/tag/v0.3.0", announce: { style, blocks: blocks(extra) } });

kiri.on({ type: "status", version: "0.3.0", app: "Kiri", ours: "kiri", context: "kiri" });

t("after updating, a wide announcement opens as a sheet, and is remembered at once", () => {
  sent.length = 0;
  kiri.on({ type: "announce", release: release("wide") });
  eq(!!q(".wn-dialog.wn-wide"), true, "the sheet");
  eq(!!q(".wn-wide .wn-poster"), true, "its picture");
  eq(q(".wn-ann-t").textContent, "Kiri Forge, now inside Kiri", "headline");
  eq(document.querySelectorAll(".wn-wide .wn-fig").length, 2, "figures");
  eq(sent.some((m) => m.cmd === "setpref" && m.name === "announceSeen" && m.value === "0.3.0"), true, "remembered");
  eq([...document.querySelectorAll(".wn-foot button")].map((b) => b.textContent.trim()), ["All changes", "View on GitHub ↗", "Got it"], "foot");
  eq(!!q(".wn-links .more svg"), true, "the GitHub link carries its mark");
});
t("feed text is text, never markup", () => {
  eq(q(".wn-ann img:not(.wn-poster)"), null, "no element from the text");
  eq(q(".wn-ann p").textContent.includes("<img src=x"), true, "shown as written");
});
t("an update check that finds nothing new leaves it open", () => {
  kiri.on({ type: "forgecheck", installed: true, current: "0.1.0", latest: "0.1.0", update_available: false });
  eq(!!q(".wn-dialog.wn-wide"), true, "still open");
});
t("All changes shows the list without the Featured section, and Back returns", () => {
  click(q('[data-wn="all"]'));
  eq(!!q(".wn-dialog.wn-wide"), false, "the card");
  eq(q(".wn-feat"), null, "the announcement stands in for Featured");
  eq(q(".wn-body").textContent.includes("Storage you control."), true, "the list");
  click(q('[data-wn="annback"]'));
  eq(!!q(".wn-dialog.wn-wide"), true, "back");
});
t("a link opens only an address the app allows", () => {
  sent.length = 0;
  click(q('.wn-links [data-wn="featlink"]'));
  eq(sent.filter((m) => m.cmd === "updatenotes").map((m) => m.name), ["https://github.com/libracoder/kiri-forge"], "sent");
  eq(NOTES_URL.test("https://github.com/libracoder/kiri/releases/../../../other/repo"), false, "no climbing out");
  eq(NOTES_URL.test("https://github.com/libracoder/kiri-forge-other"), false, "no look-alike");
  eq(NOTES_URL.test("https://runkiri.com/forge/?x=1"), false, "plain paths only");
});
t("Got it closes it, and the same release does not open it again", () => {
  click(q('.wn-foot [data-wn="close"]'));
  eq(q(".wn-dialog"), null, "closed");
  prefs.announceSeen = "0.3.0";
  kiri.on({ type: "announce", release: release("wide") });
  eq(q(".wn-dialog"), null, "not again");
  prefs.announceSeen = null;
});
t("narrow is a poster on the card, with the parts above the list", () => {
  kiri.on({ type: "announce", release: release("narrow") });
  eq(!!q(".wn-dialog:not(.wn-wide) > .wn-poster"), true, "poster on the card");
  eq(!!q(".wn-body .wn-ann.narrow .wn-ann-t"), true, "parts above the list");
  eq(q(".wn-body").textContent.includes("Storage you control."), true, "the list under them");
  eq(q('.wn-foot [data-wn="close"]').textContent.trim(), "Got it", "Got it");
  click(q('.wn-foot [data-wn="close"]'));
  prefs.announceSeen = null;
});
t("a part this Kiri does not know is skipped, whatever it is called", () => {
  kiri.on({ type: "announce", release: release("wide", [{ type: "toString" }, { type: "__proto__" }, { type: "hologram", text: "later" }, { type: "list", items: [] }, null, 7]) });
  eq(!!q(".wn-dialog.wn-wide"), true, "still drawn");
  eq(q(".wn-ann").textContent.includes("[object"), false, "nothing stray");
  click(q('.wn-foot [data-wn="close"]'));
  prefs.announceSeen = null;
});
t("a picture that is not a checked data: picture is not shown; nothing drawable is remembered and skipped", () => {
  const r = release("wide"); r.announce.blocks[0].data = "https://example.com/x.png";
  kiri.on({ type: "announce", release: r });
  eq(q(".wn-poster"), null, "no picture");
  click(q('.wn-foot [data-wn="close"]'));
  prefs.announceSeen = null; sent.length = 0;
  kiri.on({ type: "announce", release: { version: "0.3.0", notes: "", announce: { style: "wide", blocks: [{ type: "hologram" }] } } });
  eq(q(".wn-dialog"), null, "nothing to draw");
  eq(sent.some((m) => m.cmd === "setpref" && m.name === "announceSeen"), true, "remembered all the same");
  prefs.announceSeen = null;
});
t("an offered release with a wide announcement opens once by itself, with Later and Download", () => {
  const r = release("wide"); r.version = "0.4.0";
  kiri.on({ type: "update", release: r, current: "0.3.0", manual: false });
  eq(!!q(".wn-dialog.wn-wide"), true, "opened");
  eq([...document.querySelectorAll(".wn-foot .btn")].map((b) => b.textContent.trim()), ["Later", "Download"], "buttons");
  click(q('.wn-foot [data-wn="close"]'));
  eq(!!document.querySelector("#updcard [data-upd='notes']"), true, "What's new stays on the card");
});

report(R);
