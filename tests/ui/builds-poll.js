// parity: macos windows linux
// The page asks for build history only while the Builds view is open and the
// page is visible: never while hidden, never on another view, once per interval
// when visible on Builds, and once when the page becomes visible again (#1016).
const R = [];
const t = (name, fn) => { try { fn(); R.push("PASS " + name); } catch (e) { R.push("FAIL " + name + ": " + e.message); } };
const eq = (a, b, m) => { if (JSON.stringify(a) !== JSON.stringify(b)) throw new Error(m + ": got " + JSON.stringify(a) + " want " + JSON.stringify(b)); };

const realDateNow = Date.now;
let fakeNow = 1_800_000_000_000;
Date.now = () => fakeNow;

let pageHidden = false;
Object.defineProperty(document, "hidden", { configurable: true, get: () => pageHidden });

const buildsSent = () => sent.filter((m) => m.cmd === "builds").length;
const advance = (ms) => {
  const firedAt = [];
  const start = fakeNow;
  for (let elapsed = 0; elapsed < ms; elapsed += 2000) {
    fakeNow = start + elapsed;
    const before = buildsSent();
    buildsPoll();
    if (buildsSent() > before) firedAt.push(elapsed / 1000);
  }
  fakeNow = start + ms;
  return firedAt;
};

const doneBuild = { builder: "kiri-build", id: "b1", name: "app", status: "Completed", started: "2026-11-30T00:00:00Z", completed: "2026-11-30T00:00:10Z", steps: 4, done: 4, cached: 1 };
const runBuild = { builder: "kiri-build", id: "b2", name: "worker", status: "Running", started: "2026-11-30T00:01:00Z", completed: null, steps: 6, done: 2, cached: 0 };

t("opening on Containers sends no builds query across 60 s", () => {
  kiri.on({ type: "view", view: "containers" });
  sent.length = 0;
  ui.bl.items = [doneBuild];
  eq(advance(60_000), [], "idle on Containers");
  ui.bl.items = [runBuild];
  eq(advance(60_000), [], "running build while on Containers");
  eq(buildsSent(), 0, "builds sent on Containers");
});

t("other non-Builds views send no builds query across 60 s", () => {
  for (const view of ["images", "volumes", "settings"]) {
    show(view);
    sent.length = 0;
    ui.bl.items = [runBuild];
    eq(advance(60_000), [], `on ${view}`);
    eq(buildsSent(), 0, `builds sent on ${view}`);
  }
});

t("hidden page sends no builds query across 60 s even on Builds", () => {
  show("builds");
  sent.length = 0;
  pageHidden = true;
  document.dispatchEvent(new Event("visibilitychange"));
  ui.bl.items = [doneBuild];
  eq(advance(60_000), [], "hidden idle on Builds");
  ui.bl.items = [runBuild];
  eq(advance(60_000), [], "hidden running on Builds");
  eq(buildsSent(), 0, "builds sent while hidden");
});

t("visible Builds view sends one query per 15 s idle interval across 60 s", () => {
  pageHidden = false;
  ui.view = "builds";
  ui.vm = "running";
  ui.bl.items = [doneBuild];
  sent.length = 0;
  fakeNow = 1_800_000_000_000;
  const times = advance(60_000);
  eq(times.length, 4, "4 queries in 60 s");
  eq(
    [0, 15, 30, 45].map((lo) => times.filter((s) => s >= lo && s < lo + 15).length),
    [1, 1, 1, 1],
    "one per 15 s interval"
  );
  eq(buildsSent(), 4, "builds sent");
});

t("visible Builds view sends one query per 2 s interval while a build is running", () => {
  pageHidden = false;
  ui.view = "builds";
  ui.vm = "running";
  ui.bl.items = [runBuild];
  sent.length = 0;
  fakeNow = 1_800_000_000_000;
  const times = advance(60_000);
  eq(times.length, 30, "30 queries in 60 s");
  eq(buildsSent(), 30, "builds sent");
});

t("becoming visible again on Builds sends exactly one builds query", () => {
  ui.view = "builds";
  ui.vm = "running";
  ui.bl.items = [doneBuild];
  pageHidden = true;
  sent.length = 0;
  document.dispatchEvent(new Event("visibilitychange"));
  eq(buildsSent(), 0, "hiding sends none");
  pageHidden = false;
  document.dispatchEvent(new Event("visibilitychange"));
  eq(buildsSent(), 1, "showing on Builds sends one");

  // Becoming visible on another view sends none.
  ui.view = "containers";
  pageHidden = true;
  sent.length = 0;
  document.dispatchEvent(new Event("visibilitychange"));
  pageHidden = false;
  document.dispatchEvent(new Event("visibilitychange"));
  eq(buildsSent(), 0, "showing on Containers sends none");

  // Stopped VM sends none even when visible on Builds.
  ui.view = "builds";
  ui.vm = "stopped";
  sent.length = 0;
  document.dispatchEvent(new Event("visibilitychange"));
  eq(advance(60_000), [], "stopped VM ticks");
  eq(buildsSent(), 0, "stopped VM sends none");
});

// Also confirm index.html's real 2 s setInterval drives buildsPoll.
Date.now = realDateNow;
ui.vm = "running";
ui.view = "builds";
pageHidden = false;
ui.bl.items = [runBuild];
sent.length = 0;
setTimeout(() => {
  t("real 2 s timer drives buildsPoll when visible on Builds", () => {
    eq(buildsSent(), 1, "one builds query after 2.1 s");
  });
  report(R);
}, 2100);
