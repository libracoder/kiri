// parity: macos windows linux
// The account icon: one icon, last in the title bar, on every install.
// Never signed in, a person whose menu offers the ways to sign in: Continue
// with GitHub (Kiri Share's GitHub sign-in, as kiri share login), or SSO,
// which asks for a work email and asks Kiri Cloud which company it belongs
// to; single sign-on itself comes later, so it only says what it found.
// Signed in to Kiri Share, the account's initial, with who, the links and
// Sign out. Kiri Share's own Sign in buttons open the same menu. Run with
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

t("Kiri Share's own Sign in buttons open the same menu: one sign-in, not two", () => {
  show("share");
  const foot = document.querySelector(".sh-foot");
  eq(foot.textContent.replace(/\s+/g, ""), "NotsignedinSignin", "footer");
  sent.length = 0;
  foot.querySelector("[data-shlogin]").click();
  eq(!!pop()?.querySelector("[data-ac=github]") && !!pop()?.querySelector("[data-ac=sso]"), true, "the chooser");
  eq(sent.some((x) => x.type === "sharelogin"), false, "no second sign-in of its own");
  acClose();
  // Share pressed without an account: the box's Sign in opens the menu, and the share waits for it.
  show("containers");
  sh.pending = "web"; shSignin();
  eq($("sh-signin").querySelector("[data-shlogin]")?.textContent, "Sign in", "the box's button");
  items("share asks");
  click("#sh-signin [data-shlogin]");
  eq([!!$("sh-signin"), !!pop()?.querySelector("[data-ac=github]")], [false, true], "box gone, the chooser");
  click('#acpop [data-ac="github"]');
  eq(sh.pending, "web", "the share still waits");
  kiri.on({ type: "sharelogin", code: "AAAA-BBBB", uri: "https://github.com/login/device" });
  eq($("sh-signin").textContent.includes("is shared straight away"), true, $("sh-signin").textContent);
  click("#sh-signin [data-close]");
  eq(sh.pending, null, "cancelled, nothing waits");
  // Closing the menu without a choice drops the waiting share too.
  sh.pending = "web"; shSignin(); click("#sh-signin [data-shlogin]"); acClose();
  eq(sh.pending, null, "closed without a choice");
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
