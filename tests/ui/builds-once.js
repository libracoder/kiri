// Two builders that share one BuildKit (kiri and kiri-build) each report its builds:
// the Builds list shows each build once in both Table and Split views, and details
// are requested from the first builder that reported it.
const R = [];
const t = (name, fn) => { try { fn(); R.push("PASS " + name); } catch (e) { R.push("FAIL " + name + ": " + e.message); } };
const eq = (a, b, m) => { if (JSON.stringify(a) !== JSON.stringify(b)) throw new Error(m + ": got " + JSON.stringify(a) + " want " + JSON.stringify(b)); };
const at = new Date(Date.now() - 3 * 86400e3).toISOString(), end = new Date(Date.now() - 3 * 86400e3 + 93e3).toISOString();
const build = (builder, id, name) => ({ builder, id, name, status: "Completed", started: at, completed: end, steps: 12, done: 12, cached: 4 });
show("builds");
kiri.on({ type: "builds", builds: [build("kiri", "b1", "portal"), build("kiri-build", "b1", "portal"), build("kiri", "b2", "soc (siem)"), build("kiri-build", "b2", "soc (siem)"), build("kiri", "b3", "docs")] });
const trows = () => [...document.querySelectorAll('#content tbody tr.row[data-bl]')];
t("a build two builders report is listed once in Table view", () => {
  eq(trows().map((r) => r.querySelector(".link").textContent), ["portal", "soc (siem)", "docs"], "rows");
  eq(document.getElementById("n-builds").textContent, "3", "the count in the sidebar");
});
t("clicking a build in Table view opens a full page and asks the first builder", () => {
  trows()[0].click();
  eq(document.getElementById("dr-pane").hidden, true, "no drawer in table mode");
  eq(document.querySelector("#title").textContent.includes("portal"), true, "breadcrumb title");
  document.querySelector("#title [data-blback]").click();
  eq(trows().length, 3, "back to builds table");
  eq(sent.filter((s) => s.type === "build").map((s) => [s.name, s.id]), [["kiri", "b1"]], "asked b1");
});
t("in Split view, picking a build moves selection and asks the first builder", () => {
  setPref("listLayout", "split");
  const srows = () => [...document.querySelectorAll("#content .sp-item")];
  eq(srows().length, 3, "three split rows");
  srows()[1].click();
  eq(srows().map((r) => r.getAttribute("aria-selected")), ["false", "true", "false"], "after picking the second");
  eq(sent.filter((s) => s.type === "build").map((s) => [s.name, s.id]), [["kiri", "b1"], ["kiri", "b2"]], "asked");
  setPref("listLayout", "table");
});
report(R);
