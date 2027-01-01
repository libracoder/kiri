// parity: macos windows linux
// Folded, the sidebar is icons alone: no two entries may share one, and a
// Compose project wears Compose's icon wherever it shows, never the images' one.
const R = [];
const t = (name, fn) => { try { fn(); R.push("PASS " + name); } catch (e) { R.push("FAIL " + name + ": " + e.message); } };
const eq = (a, b, m) => { if (JSON.stringify(a) !== JSON.stringify(b)) throw new Error(m + ": got " + JSON.stringify(a) + " want " + JSON.stringify(b)); };
const d = (el) => el?.querySelector("path")?.getAttribute("d");
const L = { "com.docker.compose.project": "shop", "com.docker.compose.service": "web" };
ui.vm = "running";
kiri.on({ type: "lists", containers: [{ Id: "w1", Names: ["/shop-web-1"], Image: "nginx", State: "running", Status: "Up 1 hour", Created: 1, Ports: [], Labels: L }], images: [], volumes: [], networks: [] });
kiri.on({ type: "composeprojects", logos: {}, projects: [{ name: "shop", dir: "/w/shop", files: ["/w/shop/compose.yaml"], readable: true, updated: 1,
  services: [{ name: "web", image: "nginx", build: "", ports: [], volumes: [], depends: [], networks: ["default"], kinds: [] }],
  containers: [{ service: "web", id: "w1", name: "shop-web-1", image: "nginx", state: "running", status: "Up" }] }] });

t("every sidebar entry has an icon of its own", () => {
  const seen = {};
  for (const b of document.querySelectorAll("aside nav button[data-view]")) {
    const p = d(b), v = b.dataset.view;
    if (!p || p === "undefined") throw new Error(v + " has no icon");
    if (seen[p]) throw new Error(v + " and " + seen[p] + " share an icon");
    seen[p] = v;
  }
  if (Object.keys(seen).length < 8) throw new Error("only " + Object.keys(seen).length + " entries");
});
t("Images keeps the layers, Compose has the blocks", () => {
  eq(d(document.querySelector('nav button[data-view="images"]')) === PH.stack, true, "images");
  eq(d(document.querySelector('nav button[data-view="compose"]')) === PH.compose, true, "compose");
});
t("a project's row wears Compose's icon, in Compose and in Containers", () => {
  for (const v of ["compose", "containers"]) {
    show(v);
    const tile = document.querySelector('#content tr.group[data-group="shop"] .tile');
    if (v === "compose" || tile) eq(d(tile) === PH.compose, true, v);
  }
});
t("so does the project's page", () => {
  cmpOpen("shop");
  const tile = document.querySelector("#content .tile.cmp, .tile.cmp");
  eq(d(tile) === PH.compose, true, "header");
});
report(R);
