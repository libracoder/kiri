// parity: macos windows linux
// Regression for #1699: an unsaved .env edit in Compose -> Variables survives
// the list refreshes and focus/redraw events that rebuild the view behind it,
// stays isolated per project directory, preserves the caret, and handles
// concurrent saves, discards, and project removal safely.
const R = [];
const t = (name, fn) => { try { fn(); R.push("PASS " + name); } catch (e) { R.push("FAIL " + name + ": " + e.message); } };
const eq = (a, b, m) => { if (JSON.stringify(a) !== JSON.stringify(b)) throw new Error(m + ": got " + JSON.stringify(a) + " want " + JSON.stringify(b)); };
const click = (el) => el.dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true }));
const ta = () => document.querySelector("#cmp-vars-ta");
const dot = () => !!document.querySelector('[data-cmptab="vars"] .edot');
const discVisible = () => { const d = document.querySelector("[data-cmpvardiscard]"); return !!d && !d.hidden; };
const type = (text) => { ta().value = text; ta().dispatchEvent(new Event("input", { bubbles: true })); };

ui.vm = "running";
const lists = {
  type: "lists",
  containers: [
    { Id: "d1", Names: ["/shop-web-1"], Image: "nginx", State: "running", Status: "Up", Created: 1, Ports: [], Labels: { "com.docker.compose.project": "shop", "com.docker.compose.service": "web" } },
    { Id: "d2", Names: ["/blog-web-1"], Image: "nginx", State: "running", Status: "Up", Created: 1, Ports: [], Labels: { "com.docker.compose.project": "blog", "com.docker.compose.service": "web" } },
  ],
  images: [], volumes: [], networks: [],
};
const proj = { name: "shop", dir: "/w/shop", files: ["/w/shop/compose.yaml"], readable: true, error: null, updated: 1,
  services: [{ name: "web", image: "nginx", build: "", ports: [], volumes: [], depends: [], networks: [], kinds: [] }],
  containers: [{ service: "web", id: "d1", name: "shop-web-1", image: "nginx", state: "running", status: "Up" }] };
const projBlog = { name: "blog", dir: "/w/blog", files: ["/w/blog/compose.yaml"], readable: true, error: null, updated: 1,
  services: [{ name: "web", image: "nginx", build: "", ports: [], volumes: [], depends: [], networks: [], kinds: [] }],
  containers: [{ service: "web", id: "d2", name: "blog-web-1", image: "nginx", state: "running", status: "Up" }] };
const names = [{ name: "MY_TOKEN", required: true, default: false }];
const saved = (extra) => ({ type: "composevars", name: "shop", vars: {}, names, text: "", ...extra });
kiri.on(lists);
kiri.on({ type: "composeprojects", logos: {}, projects: [proj, projBlog] });
show("compose");
cmpOpen("shop");
prefs.composeVars = true;
click(document.querySelector('[data-cmptab="vars"]'));
kiri.on(saved());

const DRAFT = "NEW_VAR=typed\n";

t("typing keeps a draft, marks the tab, and shows Discard", () => {
  type(DRAFT);
  eq([ta().value, dot(), discVisible(), cmp.varDrafts.get("shop\0/w/shop")], [DRAFT, true, true, DRAFT], "draft, dot and discard");
});

t("a list refresh keeps the draft, dot, highlight, and caret position", () => {
  ta().setSelectionRange(4, 7);
  kiri.on(lists);
  eq([ta().value, dot(), document.querySelectorAll("#cmp-vars-gut div").length, ta().selectionStart, ta().selectionEnd], [DRAFT, true, 2, 4, 7], "after lists");
});

t("a redraw with the same project list keeps the draft", () => {
  kiri.on({ type: "composeprojects", logos: {}, projects: [proj, projBlog] });
  eq([ta().value, dot()], [DRAFT, true], "after composeprojects");
});

t("an unsolicited composevars answer keeps the draft and caret", () => {
  ta().setSelectionRange(2, 5);
  kiri.on(saved());
  eq([ta().value, dot(), ta().selectionStart, ta().selectionEnd], [DRAFT, true, 2, 5], "after composevars");
});

t("a plain render and a lost/regained window focus keep the draft", () => {
  render();
  window.dispatchEvent(new Event("blur"));
  window.dispatchEvent(new Event("focus"));
  kiri.on({ type: "dockersock", ok: true });
  eq([ta().value, dot()], [DRAFT, true], "after render and focus");
});

t("editing back to the saved text clears the draft", () => {
  type("");
  eq([dot(), discVisible(), cmp.varDrafts.has("shop\0/w/shop")], [false, false, false], "cleared on revert");
  type(DRAFT);
});

t("a refused Save keeps the draft and says why", () => {
  click(document.querySelector("[data-cmpvarsave]"));
  kiri.on({ type: "composevars", name: "shop", error: "PATH isn't a variable Kiri can set" });
  eq([ta().value, dot(), !!document.querySelector("#cmp-tab .warn")], [DRAFT, true, true], "after refused save");
});

t("editing while Save is in flight preserves the newer edit", () => {
  click(document.querySelector("[data-cmpvarsave]"));
  const NEWER = "NEW_VAR=typed\nEXTRA=1\n";
  type(NEWER);
  kiri.on(saved({ vars: { NEW_VAR: "typed" }, text: DRAFT }));
  eq([ta().value, dot(), cmp.varDrafts.get("shop\0/w/shop")], [NEWER, true, NEWER], "newer edit survived save ack");
});

t("a successful Save clears the draft and adopts what was kept", () => {
  type(DRAFT);
  sent.length = 0;
  click(document.querySelector("[data-cmpvarsave]"));
  eq(sent.find((m) => m.type === "composevars")?.value?.text, DRAFT, JSON.stringify(sent));
  const kept = "# note\nNEW_VAR=typed\n";
  kiri.on(saved({ vars: { NEW_VAR: "typed" }, text: kept }));
  eq([ta().value, dot(), discVisible(), cmp.varDrafts.has("shop\0/w/shop")], [kept, false, false, false], "after saved answer");
});

t("switching between projects keeps independent drafts and ignores unrelated responses", () => {
  type("SHOP_ONLY=1\n");
  click(document.querySelector("[data-cmpvarsave]"));
  // Unrelated project response must not clear shop's pending save or draft.
  kiri.on({ type: "composevars", name: "blog", vars: {}, names: [], text: "" });
  eq([ta().value, dot(), cmp.varSaving?.name], ["SHOP_ONLY=1\n", true, "shop"], "blog response did not clear shop save");
  kiri.on(saved({ error: "retry" }));

  // Switch to blog, type a separate draft, then switch back to shop.
  cmpOpen("blog");
  click(document.querySelector('[data-cmptab="vars"]'));
  kiri.on({ type: "composevars", name: "blog", vars: {}, names: [], text: "" });
  type("BLOG_ONLY=2\n");
  cmpOpen("shop");
  click(document.querySelector('[data-cmptab="vars"]'));
  kiri.on(saved({ vars: { NEW_VAR: "typed" }, text: "# note\nNEW_VAR=typed\n" }));
  eq([ta().value, dot(), cmp.varDrafts.get("blog\0/w/blog")], ["SHOP_ONLY=1\n", true, "BLOG_ONLY=2\n"], "both drafts preserved");
});

t("Discard reverts the draft and hides the dot", () => {
  click(document.querySelector("[data-cmpvardiscard]"));
  eq([ta().value, dot(), discVisible(), cmp.varDrafts.has("shop\0/w/shop")], ["# note\nNEW_VAR=typed\n", false, false, false], "after discard");
});

t("forgetting a project and reopening another directory with the same name never leaks the old draft or stale response", () => {
  type("SECRET_FROM_OLD_DIR=hunter2\n");
  sent.length = 0;
  click(document.querySelector("[data-cmpvarsave]"));
  const oldAsk = sent.find((m) => m.type === "composevars")?.value?.ask;
  eq([cmp.varDrafts.has("shop\0/w/shop"), typeof oldAsk, document.querySelector("#cmp-vars-save").disabled], [true, "number", true], "old dir draft present and Save disabled");
  // Simulate project forget + new project under the same name at a different path.
  cmpVarClear("shop");
  const projNew = { ...proj, dir: "/w/shop-other", files: ["/w/shop-other/compose.yaml"] };
  kiri.on({ type: "composeprojects", logos: {}, projects: [projNew, projBlog] });
  cmpOpen("shop");
  sent.length = 0;
  click(document.querySelector('[data-cmptab="vars"]'));
  const newAsk = sent.find((m) => m.type === "composevars")?.value?.ask;
  // A delayed response from the forgotten project's ask must be ignored.
  kiri.on(saved({ vars: { SECRET_FROM_OLD_DIR: "hunter2" }, text: "SECRET_FROM_OLD_DIR=hunter2\n", ask: oldAsk }));
  eq(cmp.vars, null, "stale response from forgotten project ignored");
  kiri.on(saved({ vars: {}, text: "", ask: newAsk }));
  eq([ta().value, dot(), cmp.varDrafts.size], ["", false, 1], "old dir secret not restored; blog draft intact");
});

t("a failed composeprojects refresh does not wipe unsaved drafts", () => {
  type("KEEP_ME=1\n");
  kiri.on({ type: "composeprojects", error: "engine stopped", logos: {}, projects: [] });
  eq([cmp.varDrafts.get("shop\0/w/shop-other"), cmp.varDrafts.get("blog\0/w/blog")], ["KEEP_ME=1\n", "BLOG_ONLY=2\n"], "drafts survive failed project list");
  const projNew = { ...proj, dir: "/w/shop-other", files: ["/w/shop-other/compose.yaml"] };
  kiri.on({ type: "composeprojects", logos: {}, projects: [projNew, projBlog] });
  cmpOpen("shop");
  click(document.querySelector('[data-cmptab="vars"]'));
  eq([ta().value, dot()], ["KEEP_ME=1\n", true], "draft restored once engine recovers");
});

t("a stale composevars reply cannot clear a newer Save and reverting during Save preserves the revert", () => {
  const beforeEl = ta();
  // Unsolicited composevars changing variable count must not rebuild textarea or reset selection.
  ta().setSelectionRange(2, 4);
  kiri.on(saved({ vars: { A: "1", B: "2" }, text: "A=1\nB=2\n" }));
  eq([ta() === beforeEl, ta().value, ta().selectionStart, ta().selectionEnd], [true, "KEEP_ME=1\n", 2, 4], "variable count change kept textarea and selection");

  // Save a new value; while in flight, a stale earlier reply is ignored, and
  // reverting back to the saved text keeps the revert after the Save ack lands.
  sent.length = 0;
  click(document.querySelector("[data-cmpvarsave]"));
  const saveAsk = sent.find((m) => m.type === "composevars")?.value?.ask;
  // Double-clicking Save while in flight must not send a second request.
  sent.length = 0;
  click(document.querySelector("[data-cmpvarsave]"));
  eq(sent.filter((m) => m.type === "composevars").length, 0, "duplicate save blocked");
  // Stale reply with an older ask must be ignored.
  kiri.on(saved({ vars: { OLD: "0" }, text: "OLD=0\n", ask: saveAsk - 1 }));
  eq([cmp.varSaving?.ask, ta().value], [saveAsk, "KEEP_ME=1\n"], "stale reply ignored");
  // User reverts to the pre-save text while Save is in flight.
  type("A=1\nB=2\n");
  // Now the Save ack arrives for KEEP_ME=1\n: it must NOT overwrite the revert!
  kiri.on(saved({ vars: { KEEP_ME: "1" }, text: "KEEP_ME=1\n", ask: saveAsk }));
  eq([ta().value, dot(), cmp.varDrafts.get("shop\0/w/shop-other"), document.querySelector("#cmp-vars-save").disabled],
    ["A=1\nB=2\n", true, "A=1\nB=2\n", false], "revert during Save survived ack and re-enabled Save");
});

t("Save A -> open B -> return to A does not deadlock in either reply order", () => {
  // Order 1: Save A arrives before Read A.
  type("ROUND1=1\n");
  sent.length = 0;
  click(document.querySelector("[data-cmpvarsave]"));
  const saveAsk1 = sent.find((m) => m.type === "composevars")?.value?.ask;
  cmpOpen("blog");
  click(document.querySelector('[data-cmptab="vars"]'));
  cmpOpen("shop");
  sent.length = 0;
  click(document.querySelector('[data-cmptab="vars"]'));
  const readAsk1 = sent.find((m) => m.type === "composevars")?.value?.ask;
  kiri.on(saved({ vars: { ROUND1: "1" }, text: "ROUND1=1\n", ask: saveAsk1 }));
  eq([!!ta(), ta().value, cmp.varSaving, document.querySelector("#cmp-vars-save").disabled], [true, "ROUND1=1\n", null, false], "Save-first loaded editor");
  // Even if the concurrent Read A carries stale pre-save text, it must not overwrite the acknowledged Save.
  kiri.on(saved({ vars: { KEEP_ME: "1" }, text: "KEEP_ME=1\n", ask: readAsk1 }));
  eq([ta().value, dot()], ["ROUND1=1\n", false], "stale Read after Save ignored");

  // Order 2: Read A arrives before Save A.
  type("ROUND2=2\n");
  sent.length = 0;
  click(document.querySelector("[data-cmpvarsave]"));
  const saveAsk2 = sent.find((m) => m.type === "composevars")?.value?.ask;
  cmpOpen("blog");
  click(document.querySelector('[data-cmptab="vars"]'));
  cmpOpen("shop");
  sent.length = 0;
  click(document.querySelector('[data-cmptab="vars"]'));
  const readAsk2 = sent.find((m) => m.type === "composevars")?.value?.ask;
  kiri.on(saved({ vars: { ROUND1: "1" }, text: "ROUND1=1\n", ask: readAsk2 }));
  eq([!!ta(), ta().value, cmp.varSaving?.ask, document.querySelector("#cmp-vars-save").disabled], [true, "ROUND2=2\n", saveAsk2, true], "Read-first loaded editor with draft");
  kiri.on(saved({ vars: { ROUND2: "2" }, text: "ROUND2=2\n", ask: saveAsk2 }));
  eq([ta().value, dot(), cmp.varSaving, document.querySelector("#cmp-vars-save").disabled], ["ROUND2=2\n", false, null, false], "Save-second cleared saving and re-enabled Save");

  // Order 3: Refused Save arrives before Read A: Read A loads the editor and keeps the Save warning.
  type("BAD_VAR=1\n");
  sent.length = 0;
  click(document.querySelector("[data-cmpvarsave]"));
  const saveAsk3 = sent.find((m) => m.type === "composevars")?.value?.ask;
  cmpOpen("blog");
  click(document.querySelector('[data-cmptab="vars"]'));
  cmpOpen("shop");
  sent.length = 0;
  click(document.querySelector('[data-cmptab="vars"]'));
  const readAsk3 = sent.find((m) => m.type === "composevars")?.value?.ask;
  kiri.on({ type: "composevars", name: "shop", error: "PATH isn't a variable Kiri can set", ask: saveAsk3 });
  kiri.on(saved({ vars: { ROUND2: "2" }, text: "ROUND2=2\n", ask: readAsk3 }));
  eq([ta().value, dot(), !!document.querySelector("#cmp-tab .warn"), cmp.varSaving], ["BAD_VAR=1\n", true, true, null], "Read after refused Save kept error warning and draft");
  click(document.querySelector("[data-cmpvardiscard]"));
});

t("Save ack arriving during a failed composeprojects refresh still completes and re-enables Save", () => {
  type("DURING_ERR=1\n");
  sent.length = 0;
  click(document.querySelector("[data-cmpvarsave]"));
  const saveAsk = sent.find((m) => m.type === "composevars")?.value?.ask;
  kiri.on({ type: "composeprojects", error: "engine stopped", logos: {}, projects: [] });
  kiri.on(saved({ vars: { DURING_ERR: "1" }, text: "DURING_ERR=1\n", ask: saveAsk }));
  const projNew = { ...proj, dir: "/w/shop-other", files: ["/w/shop-other/compose.yaml"] };
  kiri.on({ type: "composeprojects", logos: {}, projects: [projNew, projBlog] });
  cmpOpen("shop");
  click(document.querySelector('[data-cmptab="vars"]'));
  eq([cmp.varSaving, ta().value, dot(), document.querySelector("#cmp-vars-save").disabled], [null, "DURING_ERR=1\n", false, false], "Save completed across failed refresh");
});

t("delayed reply from a forgotten project arriving before the reopened project reads variables is rejected", () => {
  type("OLD_SECRET=99\n");
  sent.length = 0;
  click(document.querySelector("[data-cmpvarsave]"));
  const oldSaveAsk = sent.find((m) => m.type === "composevars")?.value?.ask;
  cmpVarClear("shop");
  const projThird = { ...proj, dir: "/w/shop-third", files: ["/w/shop-third/compose.yaml"] };
  kiri.on({ type: "composeprojects", logos: {}, projects: [projThird, projBlog] });
  cmpOpen("shop");
  // Stay on Structure tab (Variables not opened yet, so varAsk === 0): delayed ack arrives.
  kiri.on(saved({ vars: { OLD_SECRET: "99" }, text: "OLD_SECRET=99\n", ask: oldSaveAsk }));
  eq([cmp.vars, cmp.varDrafts.has("shop\0/w/shop-third")], [null, false], "delayed reply rejected before vars read");
});

t("Save ack arriving while viewing another project's Structure tab never leaves stale cached variables", () => {
  const projThird = { ...proj, dir: "/w/shop-third", files: ["/w/shop-third/compose.yaml"] };
  kiri.on({ type: "composeprojects", logos: {}, projects: [projThird, projBlog] });
  cmpOpen("shop");
  sent.length = 0;
  click(document.querySelector('[data-cmptab="vars"]'));
  const readAsk = sent.find((m) => m.type === "composevars")?.value?.ask;
  kiri.on(saved({ vars: { A: "1" }, text: "A=1\n", ask: readAsk }));
  type("A=2\n");
  sent.length = 0;
  click(document.querySelector("[data-cmpvarsave]"));
  const saveAsk = sent.find((m) => m.type === "composevars")?.value?.ask;
  // Switch to blog's Structure tab (not Variables), then let shop's Save ack land.
  cmpOpen("blog");
  sent.length = 0;
  kiri.on(saved({ vars: { A: "2" }, text: "A=2\n", ask: saveAsk }));
  eq([cmp.varSaving, cmp.vars, sent.filter((m) => m.type === "composeplan").length], [null, null, 0], "Save settled cleanly without planning blog or caching stale vars");
  // Return to shop Variables: fetches fresh values instead of showing stale A=1.
  cmpOpen("shop");
  sent.length = 0;
  click(document.querySelector('[data-cmptab="vars"]'));
  const freshAsk = sent.find((m) => m.type === "composevars")?.value?.ask;
  eq(typeof freshAsk, "number", "fresh composevars requested");
  kiri.on(saved({ vars: { A: "2" }, text: "A=2\n", ask: freshAsk }));
  eq([ta().value, dot()], ["A=2\n", false], "fresh saved text displayed");
});

t("old Save ack is rejected when project changes directory while another project is open", () => {
  type("OLD_DIR_VAL=1\n");
  sent.length = 0;
  click(document.querySelector("[data-cmpvarsave]"));
  const oldAsk = sent.find((m) => m.type === "composevars")?.value?.ask;
  // Switch to blog, then shop moves to a new directory via composeprojects.
  cmpOpen("blog");
  const projFourth = { ...proj, dir: "/w/shop-fourth", files: ["/w/shop-fourth/compose.yaml"] };
  kiri.on({ type: "composeprojects", logos: {}, projects: [projFourth, projBlog] });
  // Switch back to shop and open Variables (read pending); old Save ack arrives.
  cmpOpen("shop");
  sent.length = 0;
  click(document.querySelector('[data-cmptab="vars"]'));
  const readAsk = sent.find((m) => m.type === "composevars")?.value?.ask;
  kiri.on(saved({ vars: { OLD_DIR_VAL: "1" }, text: "OLD_DIR_VAL=1\n", ask: oldAsk }));
  eq([cmp.vars, cmp.varSaving], [null, null], "old dir Save ack rejected");
  kiri.on(saved({ vars: {}, text: "", ask: readAsk }));
  eq([ta().value, dot()], ["", false], "new directory starts clean");
});

t("moving a project while Read (with or without Save) is pending issues a fresh Read and rejects stale replies", () => {
  // Case 1: Both Save and Read pending when directory moves.
  type("MOVED_SAVE=1\n");
  sent.length = 0;
  click(document.querySelector("[data-cmpvarsave]"));
  const oldSaveAsk = sent.find((m) => m.type === "composevars")?.value?.ask;
  cmpOpen("blog");
  cmpOpen("shop");
  sent.length = 0;
  click(document.querySelector('[data-cmptab="vars"]'));
  const oldReadAsk = sent.find((m) => m.type === "composevars")?.value?.ask;
  sent.length = 0;
  const projFifth = { ...proj, dir: "/w/shop-fifth", files: ["/w/shop-fifth/compose.yaml"] };
  kiri.on({ type: "composeprojects", logos: {}, projects: [projFifth, projBlog] });
  const freshAsk1 = sent.find((m) => m.type === "composevars")?.value?.ask;
  eq([typeof freshAsk1, cmp.varSaving], ["number", null], "fresh Read sent after move with Save+Read pending");
  // Both old replies must be ignored.
  kiri.on(saved({ vars: { MOVED_SAVE: "1" }, text: "MOVED_SAVE=1\n", ask: oldSaveAsk }));
  kiri.on(saved({ vars: { STALE_READ: "1" }, text: "STALE_READ=1\n", ask: oldReadAsk }));
  eq(cmp.vars, null, "stale Save and Read rejected after move");
  kiri.on(saved({ vars: { FIFTH: "5" }, text: "FIFTH=5\n", ask: freshAsk1 }));
  eq([!!ta(), ta().value], [true, "FIFTH=5\n"], "editor loaded cleanly after move");

  // Case 2: Read-only (no pending Save) when directory moves.
  cmpOpen("blog");
  cmpOpen("shop");
  sent.length = 0;
  click(document.querySelector('[data-cmptab="vars"]'));
  const readOnlyOldAsk = sent.find((m) => m.type === "composevars")?.value?.ask;
  sent.length = 0;
  const projSixth = { ...proj, dir: "/w/shop-sixth", files: ["/w/shop-sixth/compose.yaml"] };
  kiri.on({ type: "composeprojects", logos: {}, projects: [projSixth, projBlog] });
  const freshAsk2 = sent.find((m) => m.type === "composevars")?.value?.ask;
  eq(typeof freshAsk2, "number", "fresh Read sent after move with Read-only pending");
  kiri.on(saved({ vars: { FIFTH: "5" }, text: "FIFTH=5\n", ask: readOnlyOldAsk }));
  eq(cmp.vars, null, "stale Read-only reply rejected after move");
  kiri.on(saved({ vars: { SIXTH: "6" }, text: "SIXTH=6\n", ask: freshAsk2 }));
  eq([!!ta(), ta().value], [true, "SIXTH=6\n"], "new directory loaded cleanly");
});
report(R);
