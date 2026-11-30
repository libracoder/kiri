// parity: macos windows linux
// A project made without a compose file (NO_COMPOSE_FILE) runs Start, Stop, Restart and Remove
// through the container API (not composeaction), reports real results (no Removed toast while
// containers remain, error toast on failure), shows container-labelled logs in the Logs tab,
// and hides "Show in compose file" from its member rows' menus, while a project with a compose
// file stays unchanged.
const R = [];
const t = (name, fn) => { try { fn(); R.push("PASS " + name); } catch (e) { R.push("FAIL " + name + ": " + e.message); } };
const eq = (a, b, m) => { if (JSON.stringify(a) !== JSON.stringify(b)) throw new Error(m + ": got " + JSON.stringify(a) + " want " + JSON.stringify(b)); };
const click = (el) => el.dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true }));
const $c = (q) => document.querySelector("#content " + q);
const grp = (p) => $c(`tr.group[data-group="${CSS.escape(p)}"]`);
const menuItems = () => [...document.querySelectorAll(".menu button")].map((b) => b.textContent);
const toasts = () => [...document.querySelectorAll(".toast")].map((el) => ({ err: el.classList.contains("error"), text: el.textContent.trim() }));
const clearToasts = () => document.querySelectorAll(".toast").forEach((el) => el.remove());

ui.vm = "running";
const NO_COMPOSE = "Made without a compose file";
let ctrs = [
  { Id: "d1", Names: ["/demo_a"], Image: "alpine", State: "running", Status: "Up 1 hour", Created: 10, Ports: [], Labels: { "com.docker.compose.project": "demo" } },
  { Id: "d2", Names: ["/demo_b"], Image: "alpine", State: "exited", Status: "Exited (0)", Created: 11, Ports: [], Labels: { "com.docker.compose.project": "demo" } },
  { Id: "s1", Names: ["/shop-web-1"], Image: "nginx", State: "running", Status: "Up 1 hour", Created: 12, Ports: [], Labels: { "com.docker.compose.project": "shop", "com.docker.compose.service": "web" } },
  { Id: "s2", Names: ["/shop-db-1"], Image: "postgres:16", State: "exited", Status: "Exited (0)", Created: 13, Ports: [], Labels: { "com.docker.compose.project": "shop", "com.docker.compose.service": "db" } },
];
const pushLists = () => kiri.on({ type: "lists", containers: ctrs, images: [], volumes: [], networks: [] });
const pushProjects = () => kiri.on({
  type: "composeprojects",
  logos: {},
  projects: [
    ...(ctrs.some((c) => c.Labels["com.docker.compose.project"] === "demo") ? [{
      name: "demo", dir: "", files: [], readable: false, updated: 11,
      error: NO_COMPOSE, errkey: "noComposeFile", errargs: {},
      services: [],
      containers: ctrs.filter((c) => c.Labels["com.docker.compose.project"] === "demo").map((c) => ({ service: "", id: c.Id, name: c.Names[0].slice(1), image: c.Image, state: c.State, status: c.Status })),
    }] : []),
    {
      name: "shop", dir: "/w/shop", files: ["/w/shop/compose.yaml"], readable: true, updated: 13,
      services: [
        { name: "web", image: "nginx", build: "", ports: [], volumes: [], depends: [], networks: ["default"], kinds: [] },
        { name: "db", image: "postgres:16", build: "", ports: [], volumes: [], depends: [], networks: ["default"], kinds: [] },
      ],
      containers: ctrs.filter((c) => c.Labels["com.docker.compose.project"] === "shop").map((c) => ({ service: c.Labels["com.docker.compose.service"], id: c.Id, name: c.Names[0].slice(1), image: c.Image, state: c.State, status: c.Status })),
    },
  ],
});

pushLists();
pushProjects();
show("compose");

t("Start all on label-only project sends container start for stopped members; compose project sends composeaction", () => {
  sent.length = 0;
  click(grp("demo").querySelector('[data-g="start"]'));
  eq(sent.filter((m) => m.type === "composeaction"), [], "demo must not send composeaction");
  eq(sent.filter((m) => m.type === "container").map((m) => [m.action, m.id]), [["start", "d2"]], "demo starts stopped container d2");
  ui.gacting.clear(); render();

  sent.length = 0;
  click(grp("shop").querySelector('[data-g="start"]'));
  eq(sent.filter((m) => m.type === "composeaction").map((m) => [m.name, m.value.action]), [["shop", "start"]], "shop still sends composeaction");
  eq(sent.filter((m) => m.type === "container"), [], "shop must not send container");
  ui.gacting.clear(); render();
});

t("Stop all on label-only project sends container stop for running members; compose project sends composeaction", () => {
  sent.length = 0;
  click(grp("demo").querySelector('[data-g="stop"]'));
  eq(sent.filter((m) => m.type === "composeaction"), [], "demo must not send composeaction");
  eq(sent.filter((m) => m.type === "container").map((m) => [m.action, m.id]), [["stop", "d1"]], "demo stops running container d1");
  ui.gacting.clear(); render();

  sent.length = 0;
  click(grp("shop").querySelector('[data-g="stop"]'));
  eq(sent.filter((m) => m.type === "composeaction").map((m) => [m.name, m.value.action]), [["shop", "stop"]], "shop still sends composeaction");
  ui.gacting.clear(); render();
});

t("Restart all on label-only project sends container restart for running members; compose project sends composeaction", () => {
  sent.length = 0;
  click(grp("demo").querySelector("[data-gmore]"));
  click([...document.querySelectorAll(".menu button")].find((b) => b.dataset.g === "restart"));
  eq(sent.filter((m) => m.type === "composeaction"), [], "demo must not send composeaction");
  eq(sent.filter((m) => m.type === "container").map((m) => [m.action, m.id]), [["restart", "d1"]], "demo restarts running container d1");
  ui.gacting.clear(); render();

  sent.length = 0;
  click(grp("shop").querySelector("[data-gmore]"));
  click([...document.querySelectorAll(".menu button")].find((b) => b.dataset.g === "restart"));
  eq(sent.filter((m) => m.type === "composeaction").map((m) => [m.name, m.value.action]), [["shop", "restart"]], "shop still sends composeaction");
  ui.gacting.clear(); render();
});

t("Project page Start, Stop, Restart on label-only project use container API", () => {
  cmpOpen("demo");
  kiri.on({ type: "composefile", name: "demo", error: NO_COMPOSE, errkey: "noComposeFile", errargs: {} });

  sent.length = 0;
  click(document.querySelector('#cmp-head [data-g="start"]'));
  eq(sent.filter((m) => m.type === "composeaction"), [], "page start: no composeaction");
  eq(sent.filter((m) => m.type === "container").map((m) => [m.action, m.id]), [["start", "d2"]], "page start: d2");
  ui.gacting.clear(); render();

  sent.length = 0;
  click(document.querySelector('#cmp-head [data-g="restart"]'));
  eq(sent.filter((m) => m.type === "composeaction"), [], "page restart: no composeaction");
  eq(sent.filter((m) => m.type === "container").map((m) => [m.action, m.id]), [["restart", "d1"]], "page restart: d1");
  ui.gacting.clear(); render();

  sent.length = 0;
  click(document.querySelector("#cmp-head [data-gmore]"));
  click([...document.querySelectorAll(".menu button")].find((b) => b.dataset.g === "stop"));
  eq(sent.filter((m) => m.type === "composeaction"), [], "page stop: no composeaction");
  eq(sent.filter((m) => m.type === "container").map((m) => [m.action, m.id]), [["stop", "d1"]], "page stop: d1");
  ui.gacting.clear(); render();
});

t("Logs tab on label-only project requests composelogs and renders container names without blanks", () => {
  sent.length = 0;
  click(document.querySelector('[data-cmptab="logs"]'));
  eq(sent.filter((m) => m.type === "composelogs").map((m) => m.name), ["demo"], "requests composelogs for demo");
  kiri.on({
    type: "composelogs",
    name: "demo",
    lines: [
      { svc: "demo_a", t: "2026-11-30T04:00:01Z", text: "alpha ready" },
      { svc: "demo_b", t: "2026-11-30T04:00:02Z", text: "beta started" },
    ],
  });
  const rows = [...document.querySelectorAll("#cmp-tab .cmp-logs > div")];
  eq(rows.length, 2, "two log lines");
  eq(rows.map((r) => [r.querySelector(".t").textContent, r.querySelector(".svc").textContent, r.textContent.includes("alpha ready") || r.textContent.includes("beta started")]),
    [["04:00:01", "demo_a", true], ["04:00:02", "demo_b", true]], "each line marked with container name");
});

t("Member rows of a label-only project hide Show in compose file everywhere; compose project keeps it", () => {
  // Services tab on demo project page.
  click(document.querySelector('[data-cmptab="services"]'));
  click(document.querySelector('#cmp-tab tr[data-key="d1"] [data-more]'));
  eq(menuItems().includes("Show in compose file"), false, "demo Services tab ⋯ has no Show in compose file");
  closeMenu();

  // Compose list member rows.
  cmp.open = null; render();
  click($c('tr[data-key="d1"] [data-more]'));
  eq(menuItems().includes("Show in compose file"), false, "demo list row ⋯ has no Show in compose file");
  closeMenu();

  click($c('tr[data-key="s1"] [data-more]'));
  eq(menuItems().includes("Show in compose file"), true, "shop list row ⋯ keeps Show in compose file");
  closeMenu();

  // Container detail page for demo member.
  openDetail("d1");
  click(document.querySelector('.dacts [data-more="d1"]'));
  eq(menuItems().includes("Show in compose file"), false, "demo detail page ⋯ has no Show in compose file");
  closeMenu();
  closeDetail(); show("compose");
});

t("Remove project on label-only project uses container API, toasts error on failure, and only toasts Removed once containers are gone", () => {
  closeMenu(); closeDetail(); cmp.open = null; show("compose"); render();
  clearToasts();
  sent.length = 0;
  click(grp("demo").querySelector("[data-gmore]"));
  click([...document.querySelectorAll(".menu button")].find((b) => b.dataset.g === "remove"));
  click(document.querySelector(".scrim [data-go]"));
  eq(sent.filter((m) => m.type === "composeaction"), [], "remove must not send composeaction");
  eq(sent.filter((m) => m.type === "container").map((m) => [m.action, m.id]), [["remove", "d1"], ["remove", "d2"]], "removes both containers");

  // One fails while containers remain: error toast shown, no Removed toast.
  kiri.on({ type: "notice", kind: "error", text: "cannot remove d2" });
  pushLists();
  eq(toasts().some((x) => x.err && x.text.includes("cannot remove d2")), true, "error toast shown");
  eq(toasts().some((x) => x.text.includes("Removed demo")), false, "no Removed toast while containers remain");

  // Once both containers are actually gone, Removed toast shows and group rolling clears.
  clearToasts();
  ctrs = ctrs.filter((c) => c.Labels["com.docker.compose.project"] !== "demo");
  pushLists();
  eq(ui.gacting.has("demo"), false, "rolling cleared once gone");
  eq(toasts().some((x) => !x.err && x.text.includes("Removed demo")), true, "Removed toast once containers are gone");

  // Normal compose project Remove still goes through composeaction.
  sent.length = 0;
  click(grp("shop").querySelector("[data-gmore]"));
  click([...document.querySelectorAll(".menu button")].find((b) => b.dataset.g === "remove"));
  click(document.querySelector(".scrim [data-go]"));
  eq(sent.filter((m) => m.type === "composeaction").map((m) => [m.name, m.value.action]), [["shop", "remove"]], "shop remove still sends composeaction");
});

t("Group Remove in the Containers view shows no Removed toast once containers are gone", () => {
  ui.gacting.clear();
  closeMenu(); closeDetail(); show("containers"); render();
  clearToasts();
  sent.length = 0;
  projectAction("shop", "remove");
  eq(sent.filter((m) => m.type === "composeaction"), [], "Containers view remove does not send composeaction");
  eq(sent.filter((m) => m.type === "container").map((m) => [m.action, m.id]), [["remove", "s1"], ["remove", "s2"]], "removes shop containers");

  ctrs = ctrs.filter((c) => c.Labels["com.docker.compose.project"] !== "shop");
  pushLists();
  eq(ui.gacting.has("shop"), false, "rolling cleared once gone");
  eq(toasts().some((x) => x.text.includes("Removed")), false, "no Removed toast in Containers view");
});

report(R);
