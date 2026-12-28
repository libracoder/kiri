// parity: macos windows linux
// window: 760x480
// At Kiri's minimum window width (760px), Table mode opens full-page details with
// no side drawer, and Split mode keeps Expand and Close buttons inside the viewport.
const R = [];
const t = (name, fn) => { try { fn(); R.push("PASS " + name); } catch (e) { R.push("FAIL " + name + ": " + e.message); } };
const ok = (cond, msg) => { if (!cond) throw new Error(msg); };

const now = Math.floor(Date.now() / 1000);
kiri.on({
  type: "lists",
  containers: [
    { Id: "c1", Names: ["/web"], Image: "nginx:alpine", State: "running", Status: "Up 2 hours", Created: now - 7200, Ports: [{ PublicPort: 8080, PrivatePort: 80, Type: "tcp" }], Labels: {} },
  ],
  images: [], volumes: [], networks: [],
});

show("containers");

t("Table mode opens full-page detail with no drawer inside a 760px window", () => {
  document.querySelector('#content tbody tr.row[data-key="c1"]').click();
  ok($("dr-pane").hidden === true, "no drawer in Table mode");
  ok(ui.drawer.full === true, "full page active");
  ok(!!$("title").querySelector("[data-back]"), "breadcrumb back button visible");
  $("title").querySelector("[data-back]").click();
});

t("Split mode Expand and Close buttons fit inside a 760px window", () => {
  setPref("listLayout", "split");
  $("content").querySelector('.sp-item[data-spkey="c1"]').click();
  const exp = $("dr-pane").querySelector("[data-drexpand]").getBoundingClientRect();
  const cls = $("dr-pane").querySelector("[data-drclose]").getBoundingClientRect();
  ok(exp.width > 0 && exp.right <= innerWidth, `Split Expand clipped: right=${exp.right}, innerWidth=${innerWidth}`);
  ok(cls.width > 0 && cls.right <= innerWidth, `Split Close clipped: right=${cls.right}, innerWidth=${innerWidth}`);

  // Terminal stays at least 160px tall even inside a 760x480 window in both Split and full-page modes.
  $("dr-pane").querySelector('[data-dtab="terminal"]').click();
  const splitTerm = $("dr-pane").querySelector(".term").getBoundingClientRect();
  ok(splitTerm.height >= 160, `Split Terminal too short at 760x480: height=${splitTerm.height}`);
  $("dr-pane").querySelector("[data-drexpand]").click();
  const fullTerm = $("content").querySelector(".term").getBoundingClientRect();
  ok(fullTerm.height >= 160, `Full-page Terminal too short at 760x480: height=${fullTerm.height}`);
  setPref("listLayout", "table");
});

report(R);
