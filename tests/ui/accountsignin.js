// parity: macos windows linux
// The account icon: one icon, last in the title bar, on every install.
// Never signed in, a person whose menu offers the ways to sign in: Continue
// with GitHub (Kiri Share's GitHub sign-in, as kiri share login), or SSO,
// which asks for a work email and asks Kiri Cloud which company it belongs
// to; single sign-on itself comes later, so it only says what it found.
// Signed in to Kiri Share, the account's initial, with who, the links and
// Sign out. The Share page's Sign in opens the same menu; Share pressed
// without an account goes straight to GitHub, in its own box. Run with
// scripts/ui-test.py.
const R = [];
const t = (name, fn) => { try { fn(); R.push("PASS " + name); } catch (e) { R.push("FAIL " + name + ": " + e.message); } };
const eq = (a, b, m) => { if (JSON.stringify(a) !== JSON.stringify(b)) throw new Error(m + ": got " + JSON.stringify(a) + " want " + JSON.stringify(b)); };
const seen = (el) => !!el && !el.closest("[hidden]") && getComputedStyle(el).display !== "none";
const click = (sel) => { const el = document.querySelector(sel); if (!el) throw new Error("no " + sel); el.click(); return el; };
const pop = () => $("acpop");
const popText = () => pop()?.textContent.replace(/\s+/g, " ").trim() || "";
const typeEmail = (v) => { const i = $("ac-email"); i.value = v; i.dispatchEvent(new Event("input", { bubbles: true })); };
// The engine's answer to the page's latest lookup, matched by its number.
const lastReq = () => [...sent].reverse().find((x) => x.type === "ssodiscover")?.id;
const answer = (o, req = lastReq()) => kiri.on({ type: "ssodiscover", req: String(req), ...o });
// What each state offers, compared across systems by the parity check.
const items = (state) => {
  for (const el of document.querySelectorAll("#tacct, .menu button, #acpop button, #sh-signin button")) if (seen(el)) R.push(`ITEM accountsignin ${state}: ${el.id || Object.keys(el.dataset)[0] && `${Object.keys(el.dataset)[0]}=${Object.values(el.dataset)[0]}` || el.className}`);
};
const OUT = { type: "shareaccount", signedIn: false, login: null, server: null, session: null };

show("containers");
kiri.on(OUT);

t("every install: one account icon, the last thing in the title bar, a person before any sign-in", () => {
  const b = $("tacct");
  eq(seen(b), true, "account icon");
  eq([...$("strip").querySelectorAll("button")].filter(seen).pop()?.id, "tacct", "last in the strip");
  eq($("strip-settings").compareDocumentPosition(b) & Node.DOCUMENT_POSITION_FOLLOWING ? "after" : "before", "after", "after Settings");
  eq(b.querySelector("path")?.getAttribute("d"), PH.user, "the person icon");
  eq([b.getAttribute("aria-label"), b.title], ["Account", "Sign in"], "named");
  items("plain");
});

t("its menu: Sign in, for Kiri Share or the company's team; GitHub, and SSO with four logos", () => {
  click("#tacct");
  eq(seen(pop()), true, "menu");
  eq($("tacct").getAttribute("aria-expanded"), "true", "expanded");
  const s = popText();
  for (const w of ["Sign in", "For Kiri Share, or to use Kiri with your company's team.", "Continue with GitHub", "SSO"]) eq(s.includes(w), true, `${w} in ${s}`);
  eq(pop().querySelectorAll("[data-ac=sso] .lg svg").length, 4, "Okta, Microsoft Entra, Google and Amazon, drawn");
  eq(pop().querySelectorAll("img, image, [src], [href]").length, 0, "nothing to load");
  const r = pop().getBoundingClientRect(), i = $("tacct").getBoundingClientRect();
  eq(r.top >= i.bottom && r.right <= innerWidth && r.left >= 0, true, "under the icon, inside the window");
  items("chooser");
  // A second click on the icon closes it; so does a click elsewhere, and Escape.
  click("#tacct");
  eq([!!pop(), $("tacct").getAttribute("aria-expanded")], [false, "false"], "toggled shut");
  click("#tacct"); document.querySelector("main").click();
  eq(!!pop(), false, "closed by a click elsewhere");
  click("#tacct"); document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
  eq(!!pop(), false, "closed by Escape");
});

t("Continue with GitHub is Kiri Share's GitHub sign-in: the code box, GitHub's code", () => {
  click("#tacct");
  sent.length = 0;
  click('#acpop [data-ac="github"]');
  eq(sent.map((x) => x.type).filter((x) => x.startsWith("share") || x.startsWith("account")), ["sharelogin"], "Kiri Share's sign-in, nothing else");
  eq(!!pop(), false, "menu closed");
  eq(seen($("sh-signin")), true, "the code box at once");
  kiri.on({ type: "sharelogin", code: "WDJB-MJHT", uri: "https://github.com/login/device" });
  const s = $("sh-signin").textContent;
  for (const w of ["Enter this code on GitHub", "GitHub opened in your browser.", "WDJB-MJHT", "Waiting for GitHub"]) eq(s.includes(w), true, `${w} in ${s}`);
  items("signing in with GitHub");
  sent.length = 0;
  click("#sh-signin [data-close]");
  eq(sent.some((x) => x.type === "sharecancel"), true, "cancel sent");
  eq(!!$("sh-signin"), false, "box gone");
});

t("SSO: a work email, then plain words for what Kiri Cloud found; no sign-in starts", () => {
  click("#tacct");
  click('#acpop [data-ac="sso"]');
  let s = popText();
  for (const w of ["Sign in with SSO", "Use your work email.", "Other ways to sign in"]) eq(s.includes(w), true, `${w} in ${s}`);
  eq(document.activeElement?.id, "ac-email", "the field has the focus");
  // Not an email: said at once, nothing asked.
  sent.length = 0;
  typeEmail("ada");
  click('#acpop [data-ac="find"]');
  eq(sent.some((x) => x.type === "ssodiscover"), false, "not asked");
  eq(popText().includes("Enter your work email address."), true, popText());
  typeEmail("ada@acme.dev");
  click('#acpop [data-ac="find"]');
  eq(sent.find((x) => x.type === "ssodiscover")?.value, "ada@acme.dev", "asks Kiri Cloud");
  // Its number goes as text: Windows reads a command's id only as text, and drops one sent as a number.
  eq(typeof sent.find((x) => x.type === "ssodiscover")?.id, "string", "the request number as text");
  eq(popText().includes("Looking for your company"), true, "looking");
  items("sso looking");
  const req = lastReq();
  sent.length = 0;
  answer({ sso: true, team: { slug: "acme", name: "Acme" }, provider: "Okta" }, req);
  s = popText();
  eq(s.includes("Your company's single sign-on is coming soon to Kiri."), true, s);
  eq(sent.length, 0, "nothing started: " + JSON.stringify(sent));
  eq(pop().querySelector(".go")?.dataset.ac, "github", "GitHub is the way on");
  items("sso found");
  acClose();
});

t("SSO: no company, or Kiri Cloud can't look yet, in plain words; back to the other ways", () => {
  click("#tacct"); click('#acpop [data-ac="sso"]');
  typeEmail("bo@nowhere.dev");
  click('#acpop [data-ac="find"]');
  const first = lastReq();
  answer({ sso: false, team: null, provider: null });
  eq(popText().includes("No company found for this email. Ask your admin for the team link, or sign in with GitHub."), true, popText());
  // A late answer to an earlier lookup is ignored.
  typeEmail("bo@acme.dev");
  click('#acpop [data-ac="find"]');
  answer({ sso: true, team: { slug: "x", name: "X" }, provider: "Okta" }, first);
  eq([popText().includes("coming soon"), popText().includes("Looking for your company")], [false, true], "stale answer ignored");
  answer({ sso: false, unavailable: true });
  eq(popText().includes("Single sign-on isn't available yet. Sign in with GitHub."), true, popText());
  eq(popText().includes("404") || popText().includes("error"), false, "no error dump");
  items("sso unavailable");
  // Enter in the field takes the way on: GitHub's sign-in.
  sent.length = 0;
  $("ac-email").dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true }));
  eq(sent.some((x) => x.type === "sharelogin"), true, "Enter signs in with GitHub");
  click("#sh-signin [data-close]");
  click("#tacct"); click('#acpop [data-ac="sso"]');
  click('#acpop [data-ac="back"]');
  eq(!!pop().querySelector('[data-ac="github"]'), true, "back to the choice");
  acClose();
});

t("SSO: Other ways to sign in while the field has the focus (as WebKit leaves it) goes back cleanly", () => {
  click("#tacct"); click('#acpop [data-ac="sso"]');
  typeEmail("ada@acme.dev");
  $("ac-email").focus();
  eq(document.activeElement?.id, "ac-email", "the field has the focus");
  // A script click leaves the focus where it was, as a click does in WebKit.
  click('#acpop [data-ac="back"]');
  eq(!!pop()?.querySelector('[data-ac="github"]'), true, "the choice");
  eq(pop().contains(document.activeElement) && document.activeElement.tagName, "BUTTON", "the focus stays in the menu");
  const r = pop().getBoundingClientRect(), i = $("tacct").getBoundingClientRect();
  eq(r.top >= i.bottom && r.right <= innerWidth, true, "still placed under the icon");
  acClose();
});

t("SSO: the engine may spell the email differently; the answer still lands, and the field takes 254 characters at most", () => {
  click("#tacct"); click('#acpop [data-ac="sso"]');
  eq($("ac-email").maxLength, 254, "the field's limit");
  typeEmail("a".repeat(300) + "@acme.dev");
  eq(ac.email.length, 254, "what is kept of a longer one");
  const long = "a".repeat(245) + "@acme.dev";
  typeEmail(long);
  sent.length = 0;
  click('#acpop [data-ac="find"]');
  const m = sent.find((x) => x.type === "ssodiscover");
  eq(m.value.length <= 254, true, "no more than 254 sent: " + m.value.length);
  // What the engine echoes is not what the page sent (it trims more, and cuts at 254): matched by number.
  kiri.on({ type: "ssodiscover", req: String(m.id), email: m.value.slice(0, 200) + "\u0085", sso: false, unavailable: true });
  eq([popText().includes("Looking for your company"), popText().includes("Single sign-on isn't available yet.")], [false, true], "answered, not stuck");
  eq(pop().querySelector(".go")?.disabled, false, "the way on is open");
  acClose();
});

t("SSO: Continue pressed again and again sends one lookup each, and only the last answer counts", () => {
  click("#tacct"); click('#acpop [data-ac="sso"]');
  typeEmail("ada@acme.dev");
  sent.length = 0;
  click('#acpop [data-ac="find"]');
  const a = lastReq();
  typeEmail("ada@acme.dev "); click('#acpop [data-ac="find"]');
  const b = lastReq();
  eq(a !== b && sent.filter((x) => x.type === "ssodiscover").length === 2, true, "two lookups, two numbers");
  answer({ sso: true, team: { slug: "acme", name: "Acme" } }, a);
  eq(popText().includes("Looking for your company"), true, "the first answer is not the last lookup's");
  answer({ sso: true, team: { slug: "acme", name: "Acme" } }, b);
  eq(popText().includes("coming soon"), true, popText());
  acClose();
});

t("the Share page's Sign in opens the same menu; Share pressed without an account goes straight to GitHub", () => {
  show("share");
  const foot = document.querySelector(".sh-foot");
  eq(foot.textContent.replace(/\s+/g, ""), "NotsignedinSignin", "footer");
  sent.length = 0;
  foot.querySelector("[data-shlogin]").click();
  eq(!!pop()?.querySelector("[data-ac=github]") && !!pop()?.querySelector("[data-ac=sso]"), true, "the chooser");
  eq(sent.some((x) => x.type === "sharelogin"), false, "no second sign-in of its own");
  acClose();
  // Share pressed without an account: the box says "You sign in with GitHub",
  // and its button does that. One press starts GitHub's sign-in and the box
  // turns into the code; no menu opens somewhere else, and the share waits.
  show("containers");
  sh.pending = "web"; shSignin();
  const go = $("sh-signin").querySelector("[data-shlogin]");
  eq(go?.textContent, "Continue with GitHub", "the box's button says where it goes");
  eq(go.querySelector("path")?.getAttribute("d"), PH.github, "with GitHub's mark");
  items("share asks");
  sent.length = 0;
  click("#sh-signin [data-shlogin]");
  eq([seen($("sh-signin")), !!pop()], [true, false], "the box stays, no menu");
  eq(sent.map((x) => x.type).filter((x) => x.startsWith("share")), ["sharelogin"], "one press, one sign-in");
  eq($("sh-signin").textContent.includes("Enter this code on GitHub"), true, "the code step at once");
  eq(!!$("sh-signin").querySelector("[data-shlogin]"), false, "nothing left to press twice");
  eq(sh.pending, "web", "the share still waits");
  kiri.on({ type: "sharelogin", code: "AAAA-BBBB", uri: "https://github.com/login/device" });
  eq($("sh-signin").textContent.includes("is shared straight away"), true, $("sh-signin").textContent);
  // The click that brings the window back from the browser lands on the backdrop: nothing is dropped.
  $("sh-signin").click();
  eq([!!$("sh-signin"), sh.pending], [true, "web"], "a click beside the box keeps the sign-in");
  sent.length = 0;
  click("#sh-signin [data-close]");
  eq([sh.pending, sent.some((x) => x.type === "sharecancel")], [null, true], "cancelled, nothing waits");
  // Not now, before any press: nothing starts and nothing waits.
  sh.pending = "web"; shSignin(); sent.length = 0;
  click("#sh-signin [data-close]");
  eq([!!$("sh-signin"), sh.pending, sent.some((x) => x.type === "sharelogin")], [false, null, false], "Not now");
  // Approved on GitHub: the box goes and the share starts by itself.
  sh.pending = "web"; shSignin(); click("#sh-signin [data-shlogin]"); sent.length = 0;
  kiri.on({ type: "shareaccount", signedIn: true, login: "ada", server: null, session: "abc" });
  eq([!!$("sh-signin"), sh.pending, sent.some((x) => x.type === "share" && x.name === "web")], [false, null, true], "signed in, shared");
  sh.starting.delete("web"); sh.reveal.delete("web");
  kiri.on(OUT);
});

t("the box keeps the waiting share: its options, the account menu closing, a second press, a double click", () => {
  const press = (sel, detail = 1) => document.querySelector(sel).dispatchEvent(new MouseEvent("click", { bubbles: true, detail }));
  // Shared with a password: the options wait with the name, and go with it once signed in.
  shShare("web", { code: "tide-4821" });
  eq([sh.pending, sh.pendingOpts.get("web")?.code], ["web", "tide-4821"], "name and options wait");
  // The account menu, opened and closed over the box (the title bar is still in the tab order), drops nothing.
  acOpen();
  eq(!!pop(), true, "the menu, over the box");
  acClose();
  eq([sh.pending, sh.pendingOpts.get("web")?.code, seen($("sh-signin"))], ["web", "tide-4821", true], "the box still holds the share");
  // The box opening closes the menu: one place to sign in at a time.
  acOpen(); shSignin();
  eq(!!pop(), false, "the menu gives way to the box");
  // A double click on the button: one sign-in, and its second click presses nothing where Cancel now is.
  sent.length = 0;
  press("#sh-signin [data-shlogin]");
  press("#sh-signin [data-close]", 2);
  eq([sent.map((x) => x.type).filter((x) => x.startsWith("share")), sh.pending, seen($("sh-signin"))], [["sharelogin"], "web", true], "one sign-in, not cancelled");
  // Until GitHub's code comes there is nothing to copy.
  eq($("sh-signin").querySelector("[data-shcopy]")?.disabled, true, "Copy waits for the code");
  // Pressed again from the account menu while it runs: no second sign-in.
  acGithub();
  eq(sent.filter((x) => x.type === "sharelogin").length, 1, "still one");
  kiri.on({ type: "sharelogin", code: "AAAA-BBBB", uri: "https://github.com/login/device" });
  const copy = $("sh-signin").querySelector("[data-shcopy]");
  eq([copy.disabled, copy.dataset.shcopy], [false, "AAAA-BBBB"], "the code, to copy");
  kiri.on({ type: "shareaccount", signedIn: true, login: "ada", server: null, session: "abc" });
  const sharing = sent.find((x) => x.type === "share" && x.name === "web");
  eq([!!sharing, JSON.stringify(sharing).includes("tide-4821"), sh.pendingOpts.size], [true, true, 0], "shared with its password, nothing left waiting");
  sh.starting.delete("web"); sh.reveal.delete("web"); sh.startingPass.delete("web");
  kiri.on(OUT);
});

t("a sign-in that fails or is cancelled leaves nothing to share later by itself", () => {
  // Failed at GitHub: the box goes, with the share that waited on it.
  shShare("web", { code: "tide-4821" }); click("#sh-signin [data-shlogin]");
  kiri.on({ type: "sharelogin", error: "network down" });
  eq([!!$("sh-signin"), sh.login, sh.pending, sh.pendingOpts.size], [false, null, null, 0], "nothing waits");
  // Signing in afterwards from the account menu signs in, and shares nothing.
  click("#tacct"); click('#acpop [data-ac="github"]'); sent.length = 0;
  kiri.on({ type: "shareaccount", signedIn: true, login: "ada", server: null, session: "abc" });
  eq(sent.some((x) => x.type === "share"), false, "no share nobody asked for");
  kiri.on(OUT);
  // Cancelled, and GitHub's code comes a moment late: the box stays closed.
  shShare("web"); click("#sh-signin [data-shlogin]"); click("#sh-signin [data-close]");
  eq([!!$("sh-signin"), sh.login], [false, null], "cancelled");
  kiri.on({ type: "sharelogin", code: "LATE-CODE", uri: "https://github.com/login/device" });
  eq([!!$("sh-signin"), sh.login], [false, null], "a late code opens nothing");
  // Cancelled, then Share pressed on something else, and the cancelled
  // sign-in's error comes late: the new box stays, with its share.
  shShare("web"); click("#sh-signin [data-shlogin]"); click("#sh-signin [data-close]");
  shShare("web", { code: "tide-4821" });
  const toasts = document.querySelectorAll(".toast").length;
  kiri.on({ type: "sharelogin", error: "cancelled" });
  eq([!!$("sh-signin"), sh.pending, sh.pendingOpts.size, document.querySelectorAll(".toast").length - toasts], [true, "web", 1, 0], "a late error from a cancelled sign-in touches nothing");
  click("#sh-signin [data-close]");
  // Beside the box before any press: closed, nothing waits.
  shShare("web", { code: "tide-4821" }); sent.length = 0;
  $("sh-signin").click();
  eq([!!$("sh-signin"), sh.pending, sh.pendingOpts.size, sent.some((x) => x.type === "sharelogin")], [false, null, 0, false], "a click beside it closes it");
  // Escape before any press: closed, and a later sign-in shares nothing.
  const esc = () => document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
  shShare("web", { code: "tide-4821" }); esc();
  eq([!!$("sh-signin"), sh.pending, sh.pendingOpts.size], [false, null, 0], "Escape closes it, nothing waits");
  click("#tacct"); click('#acpop [data-ac="github"]'); sent.length = 0;
  kiri.on({ type: "shareaccount", signedIn: true, login: "ada", server: null, session: "abc" });
  eq(sent.some((x) => x.type === "share"), false, "Escape, then a sign-in: no share nobody asked for");
  kiri.on(OUT);
  // Escape while GitHub is open: the sign-in is cancelled, as Cancel does.
  shShare("web"); click("#sh-signin [data-shlogin]"); sent.length = 0; esc();
  eq([!!$("sh-signin"), sh.login, sh.pending, sent.some((x) => x.type === "sharecancel")], [false, null, null, true], "Escape cancels the sign-in");
  kiri.on({ type: "sharelogin", code: "LATE-CODE", uri: "https://github.com/login/device" });
  eq([!!$("sh-signin"), sh.login], [false, null], "a late code after Escape opens nothing");
});

t("the keyboard stays in the box when it changes", () => {
  shShare("web");
  const go = $("sh-signin").querySelector("[data-shlogin]");
  go.focus(); go.click();
  eq($("sh-signin").contains(document.activeElement), true, "focus still in the box after the press");
  eq(document.activeElement.matches("[data-close]"), false, "not on Cancel, where a second Enter would undo it");
  kiri.on({ type: "sharelogin", code: "AAAA-BBBB", uri: "https://github.com/login/device" });
  eq($("sh-signin").contains(document.activeElement), true, "and after GitHub's code comes");
  // On Copy when the box is drawn again: on Copy still.
  $("sh-signin").querySelector("[data-shcopy]").focus();
  shSignin();
  eq(document.activeElement.matches("[data-shcopy]"), true, "the same button keeps the focus");
  click("#sh-signin [data-close]");
});

t("signed in to Kiri Share: the account's initial, with who, the links and Sign out", () => {
  kiri.on({ type: "shareaccount", signedIn: true, login: "ada", server: null, session: "abc" });
  const b = $("tacct");
  eq(b.querySelector(".tini")?.textContent, "A", "initial");
  eq([b.title, b.getAttribute("aria-label")], ["Kiri Share: ada", "Account"], "named");
  eq([...$("strip").querySelectorAll("button")].filter(seen).pop()?.id, "tacct", "still last");
  click("#tacct");
  eq(!!pop(), false, "no sign-in menu");
  const labels = [...document.querySelectorAll(".menu button")].map((x) => x.textContent);
  eq(labels[0].includes("ada") && labels[0].includes("personal account"), true, labels[0]);
  for (const w of ["Kiri Share links", "Sign out"]) eq(labels.some((l) => l.startsWith(w)), true, `${w} in ${labels}`);
  items("personal");
  click("#tacct");
  eq(!!document.querySelector(".menu"), false, "toggled shut");
  click("#tacct");
  click('.menu [data-tm="sharelinks"]');
  eq(ui.view, "share", "the Kiri Share links");
  click("#tacct");
  sent.length = 0;
  click('.menu [data-tm="shareout"]');
  // The fixture has links open, so it asks first (share-signout.js); its button signs out.
  eq([!!document.querySelector(".so-ask"), sent.some((x) => x.type === "sharelogout")], [true, false], "asks before signing out with links open");
  click(".so-ask [data-go]");
  eq(sent.some((x) => x.type === "sharelogout"), true, "signs out of Kiri Share");
  kiri.on(OUT);
  eq(!!document.querySelector(".so-ask"), false, "and the question goes when the account says signed out");
  eq([!!$("tacct").querySelector(".tini"), $("tacct").querySelector("path")?.getAttribute("d")], [false, PH.user], "back to the person");
  show("containers");
});

t("a sign-in that finishes closes the menu and shows the initial", () => {
  click("#tacct");
  kiri.on({ type: "shareaccount", signedIn: true, login: "bo", server: null, session: "s2" });
  eq([!!pop(), $("tacct").querySelector(".tini")?.textContent], [false, "B"], "signed in");
  kiri.on(OUT);
});

t("names are text, never HTML", () => {
  kiri.on({ type: "shareaccount", signedIn: true, login: "<b>x</b>", server: null, session: "s3" });
  eq($("tacct").querySelector("b"), null, "a login is text");
  click("#tacct");
  eq(document.querySelector(".menu .tm-who b b"), null, "in the menu too");
  click("#tacct");
  kiri.on(OUT);
  click("#tacct"); click('#acpop [data-ac="sso"]'); typeEmail("a@b.co"); click('#acpop [data-ac="find"]');
  answer({ sso: true, team: { slug: "b", name: "<img src=x>" }, provider: "<i>P</i>" });
  eq(pop().querySelector("img, i:not(.sh-spin)"), null, "discovered names never reach the page");
  acClose();
});

// An answer that never comes: the spinner stops and says single sign-on isn't available.
(async () => {
  click("#tacct"); click('#acpop [data-ac="sso"]');
  ac.wait = 10;
  typeEmail("ada@acme.dev"); click('#acpop [data-ac="find"]');
  await new Promise((r) => setTimeout(r, 60));
  t("SSO: no answer at all stops looking after a while, in plain words", () => {
    eq([ac.busy, popText().includes("Looking for your company"), popText().includes("Single sign-on isn't available yet.")], [false, false, true], popText());
    eq(pop().querySelector(".go")?.disabled, false, "the way on is open");
  });
  ac.wait = 20000;
  acClose();
  report(R);
})();
