// parity: macos windows linux
// Containers labelled only with com.docker.compose.project (no com.docker.compose.service)
// never produce a phantom "Not created" service row in the Compose list or Services tab.
const R = [];
const t = (name, fn) => { try { fn(); R.push("PASS " + name); } catch (e) { R.push("FAIL " + name + ": " + e.message); } };
const eq = (a, b, m) => { if (JSON.stringify(a) !== JSON.stringify(b)) throw new Error(m + ": got " + JSON.stringify(a) + " want " + JSON.stringify(b)); };
const click = (el) => el.dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true }));
ui.vm = "running";

const supabaseContainers = [
  { Id: "c1", Names: ["/supabase_auth_my-project"], Image: "public.ecr.aws/supabase/gotrue:v2", State: "running", Status: "Up 1 hour", Created: 1, Ports: [],
    Labels: { "com.docker.compose.project": "my-project", "com.supabase.cli.project": "my-project", "com.supabase.cli.workdir": "/tmp/my-project" } },
  { Id: "c2", Names: ["/supabase_db_my-project"], Image: "supabase/postgres:15", State: "running", Status: "Up 1 hour", Created: 2, Ports: [],
    Labels: { "com.docker.compose.project": "my-project", "com.supabase.cli.project": "my-project", "com.supabase.cli.workdir": "/tmp/my-project" } },
  { Id: "c3", Names: ["/supabase_kong_my-project"], Image: "library/kong:2.8.1", State: "running", Status: "Up 1 hour", Created: 3, Ports: [],
    Labels: { "com.docker.compose.project": "my-project", "com.supabase.cli.project": "my-project", "com.supabase.cli.workdir": "/tmp/my-project" } },
  { Id: "s1", Names: ["/shop-db-1"], Image: "postgres:16", State: "running", Status: "Up 1 hour", Created: 4, Ports: [],
    Labels: { "com.docker.compose.project": "shop", "com.docker.compose.service": "db" } },
];
const members = supabaseContainers.slice(0, 3).map((c) => ({ service: "", id: c.Id, name: c.Names[0].slice(1), image: c.Image, state: c.State, status: c.Status }));

kiri.on({ type: "lists", containers: supabaseContainers, images: [], volumes: [], networks: [] });

// Even if an empty-name service object were present in p.services, cmpUnmade must not invent a Not created row.
kiri.on({
  type: "composeprojects",
  logos: {},
  projects: [
    {
      name: "my-project", dir: "", files: [], readable: false, updated: 3,
      error: "Made without a compose file", errkey: "noComposeFile", errargs: {},
      services: [{ name: "", image: "public.ecr.aws/supabase/gotrue:v2", build: "", ports: [], volumes: [], depends: [], networks: [], kinds: [] }],
      containers: members,
    },
    {
      name: "shop", dir: "/w/shop", files: ["/w/shop/compose.yaml"], readable: true, updated: 4,
      services: [
        { name: "db", image: "postgres:16", build: "", ports: [], volumes: [], depends: [], networks: ["default"], kinds: [] },
        { name: "mailer", image: "axllent/mailpit:latest", build: "", ports: [], volumes: [], depends: [], networks: ["default"], kinds: [] },
      ],
      containers: [{ service: "db", id: "s1", name: "shop-db-1", image: "postgres:16", state: "running", status: "Up" }],
    },
  ],
});
show("compose");

t("no phantom Not created row even if services carries an unnamed entry", () => {
  eq(document.querySelectorAll('#content tr.unmade[data-cmpsvc="my-project"]').length, 0, "no unmade rows for my-project");
  eq(document.querySelectorAll('#content tr.unmade[data-cmpsvc="shop"]').length, 1, "real unmade service mailer stays");
});

// With fixed engine output (services: []), list, Services tab, header count, and Structure tab stay clean.
kiri.on({
  type: "composeprojects",
  logos: {},
  projects: [
    {
      name: "my-project", dir: "", files: [], readable: false, updated: 3,
      error: "Made without a compose file", errkey: "noComposeFile", errargs: {},
      services: [],
      containers: members,
    },
  ],
});

t("label-only project shows its containers, 0 unmade rows, — services count, and No services on Structure", () => {
  eq(document.querySelectorAll('#content tr[data-key="c1"], #content tr[data-key="c2"], #content tr[data-key="c3"]').length, 3, "all 3 containers shown");
  eq(document.querySelectorAll('#content tr.unmade').length, 0, "no unmade rows");
  cmpOpen("my-project");
  kiri.on({ type: "composefile", name: "my-project", error: "Made without a compose file", errkey: "noComposeFile", errargs: {} });
  const dd = [...document.querySelectorAll("#cmp-head .dfacts div")].map((d) => [d.querySelector("dt").textContent, d.querySelector("dd").textContent]);
  eq(dd.find(([k]) => k === "Services")[1], "—", "Services count is —");
  eq($("cmp-tab").textContent.trim(), "No services", "Structure tab shows No services");
  click(document.querySelector('[data-cmptab="services"]'));
  eq(document.querySelectorAll("#cmp-tab tbody tr").length, 3, "3 container rows on Services tab");
  eq(document.querySelectorAll("#cmp-tab tr.unmade").length, 0, "0 unmade rows on Services tab");
});

report(R);
