// Signing out of Kiri Cloud closes every link this window opened, so with any
// open it asks first: which links stop, what stays up, and one button that
// says what it does. With none open it signs out at once, as before.
kiri.on({ type: "status", version: "0.1.4", dev: true, app: "Kiri Dev", ours: "kiri-test", context: "kiri-test" });
const R = [];
const t = (name, fn) => { try { fn(); R.push("PASS " + name); } catch (e) { R.push("FAIL " + name + ": " + e.message); } };
const eq = (a, b, m) => { if (JSON.stringify(a) !== JSON.stringify(b)) throw new Error(m + ": got " + JSON.stringify(a) + " want " + JSON.stringify(b)); };
const text = (el) => el?.textContent.replace(/\s+/g, " ").trim();
const dlg = () => document.querySelector(".scrim .so-ask");
const rows = () => [...dlg().querySelectorAll(".so-list .sh-mrow")];
const outs = () => sent.filter((x) => x.type === "sharelogout").length;
const signedIn = () => kiri.on({ type: "shareaccount", signedIn: true, login: "octo", session: "ks_7f3a9c21e04b" });
const askOut = () => { show("share"); document.querySelector("[data-shlogout]").click(); };
const NOW = Date.now() / 1000;
const FLOWER = { name: "flower-demo-x1ab23", label: "flower-demo", url: "https://flower-demo-x1.runkiri.cloud", host: "paul-mbp", kind: "cli", program: "kiri share", target: "localhost:8088", started: NOW - 2520, mine: false, where: "here" };
const STATUS = { name: "status-e5wdab", label: "status", url: "https://status-e5wd.runkiri.cloud", host: "paul-desktop", kind: "app", program: "Kiri", target: "status (localhost:8090)", started: NOW - 7500, mine: false, where: "external" };

// The fixture: web and api live, postgres still getting its link.
t("with links open, Sign out asks first and signs nobody out", () => {
  sent.length = 0; askOut();
  eq(!!dlg(), true, "the question");
  eq(outs(), 0, "nothing sent yet");
  eq(dlg().getAttribute("role"), "alertdialog", "an alert");
  eq(text(dlg().querySelector("h3")), "Sign out of Kiri Cloud?", "title");
  eq(text(dlg().querySelector("p")), "These 3 links stop the moment you sign out. Anyone who opens one will get an error.", "what happens");
  eq(document.activeElement === dlg().querySelector("[data-close]"), true, "Cancel has the focus");
});
t("it lists the links that stop: name and address, and one still getting its link says so", () => {
  eq(rows().map((r) => text(r.querySelector(".sh-mmain b"))).sort(), ["api", "postgres", "web"], "names");
  const by = (n) => rows().find((r) => text(r.querySelector(".sh-mmain b")) === n);
  eq(text(by("web").querySelector(".sh-mmain span")), "web-k3x9.runkiri.cloud", "address, without https://");
  eq(text(by("postgres").querySelector(".sh-mmain span")), "Getting a link…", "no address yet");
  eq(by("web").classList.contains("live") && by("postgres").classList.contains("wait"), true, "their states");
});
t("the button says what it does", () => {
  eq(text(dlg().querySelector("[data-go]")), "Stop 3 links and sign out", "label");
  eq(dlg().querySelector("[data-go]").classList.contains("danger"), true, "red");
});
t("the containers are said to keep running; no other links, no line about them", () => {
  eq([...dlg().querySelectorAll(".keeps span")].map(text), ["Your containers keep running."], "what stays");
});
t("the rows fit the dialog: nothing runs past its edge", () => {
  const d = dlg().getBoundingClientRect();
  for (const r of rows()) { const b = r.getBoundingClientRect(); eq(b.left >= d.left && b.right <= d.right, true, "row inside"); }
  const go = dlg().querySelector("[data-go]").getBoundingClientRect();
  eq(go.right <= d.right && go.height < 40, true, "the button on one line, inside");
});
t("Cancel closes it and nobody is signed out", () => {
  dlg().querySelector("[data-close]").click();
  eq(!!dlg(), false, "closed"); eq(outs(), 0, "nothing sent");
});
t("Esc closes it too, and so does a click outside", () => {
  askOut(); document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" }));
  eq(!!dlg(), false, "Esc");
  askOut(); document.querySelector(".scrim").click();
  eq(!!dlg(), false, "outside"); eq(outs(), 0, "nothing sent");
});
t("pressing Sign out twice opens one question", () => {
  askOut(); document.querySelector("[data-shlogout]").click();
  eq(document.querySelectorAll(".so-ask").length, 1, "one");
  dlg().querySelector("[data-close]").click();
});
t("the busiest link comes first, marked", () => {
  sh.items.get(2).wave[SH_BARS - 1] = 7;
  askOut();
  eq(text(rows()[0].querySelector(".sh-mmain b")), "api", "first");
  eq(rows().map((r) => r.classList.contains("busy")), [true, false, false], "marked");
  dlg().querySelector("[data-close]").click(); sh.items.get(2).wave[SH_BARS - 1] = 0;
});
t("links this window didn't open stay up, and it says how many", () => {
  kiri.on({ type: "sharetunnels", items: [FLOWER, STATUS], limit: 10 });
  askOut();
  eq([...dlg().querySelectorAll(".keeps span")].map(text), ["2 other links on your account stay up.", "Your containers keep running."], "two");
  eq(rows().length, 3, "and they aren't in the list of links that stop");
  dlg().querySelector("[data-close]").click();
  kiri.on({ type: "sharetunnels", items: [STATUS], limit: 10 });
  askOut();
  eq(text(dlg().querySelector(".keeps span")), "1 other link on your account stays up.", "one");
  dlg().querySelector("[data-close]").click();
  kiri.on({ type: "sharetunnels", items: [], limit: 10 });
});
t("the account menu's Sign out asks the same question", () => {
  sent.length = 0; $("tacct").click();
  document.querySelector('.menu [data-tm="shareout"]').click();
  eq(!!dlg(), true, "asks"); eq(outs(), 0, "nothing sent");
  dlg().querySelector("[data-close]").click();
});
t("the button signs out once, and the question stays, saying so, till the account says signed out", () => {
  sent.length = 0; askOut();
  dlg().querySelector("[data-go]").click();
  eq(outs(), 1, "sent");
  eq(!!dlg(), true, "still there");
  eq(text(dlg().querySelector("[data-go]")), "Signing out…", "says so");
  eq([...dlg().querySelectorAll("button")].every((b) => b.disabled), true, "buttons off");
  dlg().querySelector("[data-go]").click(); document.querySelector(".scrim").click();
  eq(outs(), 1, "not twice"); eq(!!dlg(), true, "a click outside leaves it while it works");
  kiri.on({ type: "shareaccount", signedIn: false });
  eq(!!dlg(), false, "closed when signed out");
  eq(sh.outDone, null, "and nothing is left waiting");
});
t("Esc puts the question away while it works, and the sign-out goes on", () => {
  signedIn(); sent.length = 0; askOut();
  dlg().querySelector("[data-go]").click();
  document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" }));
  eq(!!dlg(), false, "away"); eq(outs(), 1, "sent once"); eq(sh.outDone, null, "nothing left waiting");
  kiri.on({ type: "shareaccount", signedIn: false });
});
t("one link: the words are singular", () => {
  signedIn(); for (const id of [2, 3]) sh.items.delete(id);
  askOut();
  eq(text(dlg().querySelector("p")), "This link stops the moment you sign out. Anyone who opens it will get an error.", "what happens");
  eq(text(dlg().querySelector("[data-go]")), "Stop 1 link and sign out", "label");
  eq(rows().length, 1, "one row"); eq(!!dlg().querySelector(".so-more"), false, "no more-line");
  dlg().querySelector("[data-close]").click();
});
t("six links: four are listed and the rest counted", () => {
  for (let id = 11; id <= 15; id++) { kiri.on({ type: "share", id, source: "svc" + id, target: `svc${id} (localhost:${4000 + id})`, state: "connecting" }); kiri.on({ type: "share", id, state: "live", url: `https://svc${id}-ab12.runkiri.cloud` }); }
  askOut();
  eq(rows().length, 4, "four rows");
  eq(text(dlg().querySelector(".so-more")), "+2 more", "the rest");
  eq(text(dlg().querySelector("[data-go]")), "Stop 6 links and sign out", "the button counts them all");
  dlg().querySelector("[data-close]").click();
  for (let id = 11; id <= 15; id++) sh.items.delete(id);
});
t("a paused link and one that ended aren't links that stop", () => {
  sh.items.set(21, { id: 21, source: "api", target: "api (localhost:3000)", state: "paused", paused: true, wave: new Array(SH_BARS).fill(0), last: null });
  sh.items.set(22, { id: 22, source: "postgres", target: "postgres (localhost:5432)", state: "ended", error: true, reason: "The plan allows 3 links at once", wave: new Array(SH_BARS).fill(0), last: null });
  askOut();
  eq(rows().map((r) => text(r.querySelector(".sh-mmain b"))), ["web"], "only the open one");
  dlg().querySelector("[data-close]").click();
});
t("with nothing open, Sign out signs out at once, with no question", () => {
  sh.items.delete(1); sent.length = 0; askOut();
  eq(!!dlg(), false, "no question"); eq(outs(), 1, "signed out");
  sent.length = 0; signedIn(); $("tacct").click(); document.querySelector('.menu [data-tm="shareout"]').click();
  eq(!!dlg(), false, "nor from the menu"); eq(outs(), 1, "signed out");
});
report(R);
