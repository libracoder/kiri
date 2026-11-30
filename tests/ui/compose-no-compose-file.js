// parity: macos windows linux
// A project made outside Compose (only com.docker.compose.project, no compose-file or working_dir labels)
// shows a plain informational line instead of the missing-compose-file warning; a project whose file labels
// point to a missing file keeps the warning.
const R = [];
const t = (name, fn) => { try { fn(); R.push("PASS " + name); } catch (e) { R.push("FAIL " + name + ": " + e.message); } };
const eq = (a, b, m) => { if (JSON.stringify(a) !== JSON.stringify(b)) throw new Error(m + ": got " + JSON.stringify(a) + " want " + JSON.stringify(b)); };
const click = (el) => el.dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true }));
ui.vm = "running";
const NO_FILE = "Kiri can't find this project's compose file";
const NO_COMPOSE = "Made without a compose file";
const PLAIN_LINE = "Made without a compose file. Logs, Start, Stop and Remove work.";
const WARN_LINE = "Kiri can't find this project's compose file. Its logs, Start, Stop and Remove still work.";

kiri.on({
  type: "lists",
  containers: [
    { Id: "lo1", Names: ["/label-only"], Image: "alpine", State: "running", Status: "Up 1 hour", Created: 1, Ports: [], Labels: { "com.docker.compose.project": "demo" } },
    { Id: "sh1", Names: ["/shop-db-1"], Image: "postgres:16", State: "running", Status: "Up 1 hour", Created: 1, Ports: [], Labels: { "com.docker.compose.project": "shop", "com.docker.compose.service": "db" } },
  ],
  images: [], volumes: [], networks: [],
});
kiri.on({
  type: "composeprojects",
  logos: {},
  projects: [
    {
      name: "demo", dir: "", files: [], readable: false, updated: 1,
      error: NO_COMPOSE, errkey: "noComposeFile", errargs: {},
      services: [],
      containers: [{ service: "", id: "lo1", name: "label-only", image: "alpine", state: "running", status: "Up" }],
    },
    {
      name: "shop", dir: "/missing/shop", files: ["/missing/shop/compose.yaml"], readable: false, updated: 1,
      error: NO_FILE, errkey: "noFile", errargs: {},
      services: [{ name: "db", image: "postgres:16", build: "", ports: [], volumes: [], depends: [], networks: ["default"], kinds: [] }],
      containers: [{ service: "db", id: "sh1", name: "shop-db-1", image: "postgres:16", state: "running", status: "Up" }],
    },
  ],
});
show("compose");

t("label-only project shows an info row, not a warning, in the Compose list", () => {
  const r = document.querySelector('#content tr.warnrow[data-cmpnote="demo"]');
  if (!r) throw new Error("missing notice row for demo");
  eq([r.classList.contains("info"), !!r.querySelector(".tile.note"), !!r.querySelector(".tile.warn")], [true, true, false], "info style");
  eq(r.querySelector(".name > div[title]").title, PLAIN_LINE, "full text");
  eq([r.querySelector(".wtitle").textContent, r.querySelector(".sub-name").textContent], ["Made without a compose file.", "Logs, Start, Stop and Remove work."], "split lines");
  eq(r.textContent.includes(NO_FILE), false, "no missing-file warning");
});

t("project with missing compose file keeps the warning row", () => {
  const r = document.querySelector('#content tr.warnrow[data-cmpnote="shop"]');
  if (!r) throw new Error("missing notice row for shop");
  eq([r.classList.contains("info"), !!r.querySelector(".tile.warn")], [false, true], "warn style");
  eq(r.querySelector(".name > div[title]").title, WARN_LINE, "missing-file warning kept");
});

t("label-only project page shows the plain line once, not as a warning or read error", () => {
  cmpOpen("demo");
  kiri.on({ type: "composefile", name: "demo", error: NO_COMPOSE, errkey: "noComposeFile", errargs: {} });
  const w = $("cmp-warn");
  eq([w.textContent, !!w.querySelector("p.warn"), !!w.querySelector("p.muted")], [PLAIN_LINE, false, true], "Structure tab note");
  eq(w.textContent.includes("Kiri can't read the compose file"), false, "not wrapped in read error");

  click(document.querySelector('[data-cmptab="file"]'));
  const content = $("content").textContent;
  eq([content.split(PLAIN_LINE).length - 1, !!$("cmp-tab").querySelector("p.warn"), !!$("cmp-tab").querySelector("p.muted")], [1, false, true], "File tab once, muted");
  eq(content.includes("isn't on this computer"), false, "not wrapped in file-missing error");
});

t("label-only notice translates in another language", () => {
  setPref("lang", "de");
  cmp.key = ""; render();
  const DE = "Ohne Compose-Datei erstellt. Logs, Starten, Stoppen und Entfernen funktionieren.";
  eq($("cmp-tab").textContent, DE, "File tab in German");
  cmp.open = null; render();
  const r = document.querySelector('#content tr.warnrow[data-cmpnote="demo"]');
  eq(r.querySelector(".name > div[title]").title, DE, "List row in German");
  setPref("lang", "en");
});

report(R);
