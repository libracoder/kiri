// parity: macos windows linux
// Only the native folder picker supplies a path. Creating opens the editor without applying.
ui.vm = "running";
kiri.on({ type: "lists", containers: [], images: [], volumes: [], networks: [] });
show("compose");
const listProjects = (projects) => kiri.on({ type: "composeprojects", ask: cmp.askN, projects, logos: {} });
listProjects([]);
const createButton = () => document.querySelector("#hright [data-cmpcreate]");
const check = (ok, label) => (ok ? "PASS " : "FAIL ") + label;
sent.length = 0;
createButton()?.click();
const results = [check(sent.length === 1 && sent[0].type === "composecreate" && !sent[0].name && !sent[0].value, "Create Compose requests a folder without passing a path")];
kiri.on({ type: "composeopened", error: "compose.yml already exists" });
results.push(check(!cmp.open && !cmp.opening && document.querySelector(".toast")?.textContent.includes("compose.yml"), "a conflict leaves the dashboard open and explains why"));
const project = { name: "demo", dir: "/w/demo", files: ["/w/demo/docker-compose.yaml"], readable: true, fresh: true, services: [], containers: [] };
kiri.on({ type: "composeopened", name: project.name, created: true });
listProjects([project]);
const text = "services: {}\n";
kiri.on({ type: "composefile", name: project.name, path: project.files[0], text, hash: "h1" });
results.push(check(cmp.tab === "file" && $("cmp-ta")?.value === text && !sent.some((m) => m.type === "composeapply"), "new project opens ready to edit without starting services"));
const editor = $("cmp-ta");
if (editor) {
  editor.value = "services:\n  web:\n    image: nginx\n";
  editor.dispatchEvent(new Event("input"));
  results.push(check(!editor.readOnly && cmp.draft === editor.value && cmpDirty(), "the file accepts edits"));
}
document.querySelector("[data-cmpback]").click();
results.push(check(!!createButton(), "Create Compose remains available with projects"));
kiri.on({ type: "composeopened", name: project.name });
listProjects([project]);
results.push(check(cmp.tab === "structure", "opening an existing file still shows Structure"));
report(results);
