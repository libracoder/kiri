// Images → Layers → Files: clicking a layer asks for its tar entries and
// shows what that layer writes or deletes; the search stays in the panel and
// the panel goes away on Close (#1161).
const R = [];
const t = (name, fn) => { try { fn(); R.push("PASS " + name); } catch (e) { R.push("FAIL " + name + ": " + e.message); } };
const eq = (a, b, m) => { if (JSON.stringify(a) !== JSON.stringify(b)) throw new Error(m + ": got " + JSON.stringify(a) + " want " + JSON.stringify(b)); };
const click = (el) => el.dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true }));
const NAME = "demo:1", ID = "sha256:" + "ab".repeat(32);
const A = "sha256:" + "11".repeat(32), B = "sha256:" + "22".repeat(32);
const rows = () => [...document.querySelectorAll("#layer-files-list .lf-row")];
kiri.on({ type: "lists", volumes: [], networks: [], containers: [],
  images: [{ Id: ID, RepoTags: [NAME], RepoDigests: [], Size: 4096, Created: Date.now() / 1000 }] });
show("images");
openImage(NAME);
kiri.on({ type: "imagelayers", name: NAME, images: [{ platform: "linux/arm64", size: 4096, config: {},
  layers: [{ by: "COPY app", size: 2048, digest: A }, { by: "ENV PATH=x", empty: true, size: 0 }, { by: "ADD rootfs", size: 2048, digest: B, base: true }] }] });

t("a layer row is a control, a settings-only line is not", () => {
  const lines = [...document.querySelectorAll("#content .bl-layer")];
  eq([lines.length, lines[0].dataset.layerfiles, lines[0].dataset.layername, lines[1].dataset.layerfiles], [3, A, NAME, undefined], "rows");
});

t("clicking a layer asks the app for its files and shows the panel", () => {
  sent.length = 0;
  click(document.querySelector(`[data-layerfiles="${A}"]`));
  eq(sent.find((m) => m.type === "imagelayerfiles"), { type: "imagelayerfiles", cmd: "imagelayerfiles", name: NAME, id: A }, JSON.stringify(sent));
  eq([!!document.querySelector(".bl-lfiles #layer-files-q"), !!document.querySelector(`[data-layerfiles="${A}"].picked`), document.querySelector("#layer-files-list").textContent.includes("Loading")], [true, true, true], "panel");
});

t("the answer shows writes, deletions, types and sizes", () => {
  kiri.on({ type: "imagelayerfiles", name: NAME, id: A, truncated: false, files: [
    { path: "app/bin", size: 2048, kind: "file", mode: 493, op: "write", link: "" },
    { path: "etc/old", size: 0, kind: "none", mode: 0, op: "delete", link: "" },
    { path: "usr/link", size: 0, kind: "symlink", mode: 511, op: "write", link: "../app/bin" },
  ] });
  eq(rows().map((r) => [r.querySelector(".lf-op").textContent, r.querySelector(".lf-path").textContent, r.classList.contains("del")]),
    [["+", "app/bin", false], ["−", "etc/old", true], ["+", "usr/link", false]], "rows");
  eq(document.querySelector(".lf-bar").textContent.includes("3"), true, "count");
  eq(document.querySelector(`[title="../app/bin"]`), rows()[2], "link target in the title");
});

t("search filters in place without re-rendering the page or losing the caret", () => {
  const q = document.querySelector("#layer-files-q");
  q.value = "etc/";
  q.dispatchEvent(new Event("input", { bubbles: true }));
  eq([rows().length, rows()[0].querySelector(".lf-path").textContent, document.activeElement === q || document.querySelector("#layer-files-q") === q], [1, "etc/old", true], "filtered");
  q.value = "nothing-here";
  q.dispatchEvent(new Event("input", { bubbles: true }));
  eq([rows().length, document.querySelector("#layer-files-list").textContent.includes("No matches")], [0, true], "no matches");
  q.value = "";
  q.dispatchEvent(new Event("input", { bubbles: true }));
  eq(rows().length, 3, "cleared");
});

t("a refused read says why, and picking another layer starts fresh", () => {
  kiri.on({ type: "imagelayerfiles", name: NAME, id: A, error: "this layer's contents are no longer in Kiri's store" });
  eq([rows().length, document.querySelector("#layer-files-list").textContent.includes("no longer in Kiri's store")], [0, true], "error");
  sent.length = 0;
  click(document.querySelector(`[data-layerfiles="${B}"]`));
  eq([sent.find((m) => m.type === "imagelayerfiles")?.id, !!document.querySelector(`[data-layerfiles="${B}"].picked`), document.querySelector("#layer-files-list").textContent.includes("Loading")], [B, true, true], "other layer");
});

t("Close removes the panel and no layer stays picked", () => {
  click(document.querySelector("[data-layerclose]"));
  eq([!!document.querySelector(".bl-lfiles"), document.querySelectorAll(".bl-layer.picked").length, ui.layerFiles.id], [false, 0, ""], "closed");
});
report(R);
