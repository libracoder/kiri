// parity: macos windows linux
// A project's page has a button that pulls newer images and recreates what changed: an Apply of the saved
// file with `pull`. Not there while the file has edits or an Apply runs.
const R = [];
const t = (name, fn) => { try { fn(); R.push("PASS " + name); } catch (e) { R.push("FAIL " + name + ": " + e.message); } };
const eq = (a, b, m) => { if (JSON.stringify(a) !== JSON.stringify(b)) throw new Error(m + ": got " + JSON.stringify(a) + " want " + JSON.stringify(b)); };
const click = (el) => el.dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true }));
const TEXT = "services:\n  web:\n    image: nginx:1\n";
const services = [{ name: "web", image: "nginx:1", build: "", ports: [], volumes: [], depends: [], networks: [], kinds: [] }];
const file = () => kiri.on({ type: "composefile", name: "shop", path: "/w/shop/compose.yaml", mtime: 1, hash: "h1", text: TEXT });
const plan = () => kiri.on({ type: "composeplan", name: "shop", seq: cmp.seq, steps: [{ n: "web", act: "same" }], services });
const pull = () => $("cmp-acts").querySelector("[data-cmppull]");
const applies = () => sent.filter((s) => s.type === "composeapply");
ui.vm = "running";
kiri.on({ type: "lists", containers: [{ Id: "w1", Names: ["/shop-web-1"], Image: "nginx:1", State: "running", Status: "Up 1 hour", Created: 1, Ports: [], Labels: { "com.docker.compose.project": "shop", "com.docker.compose.service": "web" } }], images: [], volumes: [], networks: [] });
show("compose");
kiri.on({ type: "composeprojects", logos: {}, projects: [{ name: "shop", dir: "/w/shop", files: ["/w/shop/compose.yaml"], readable: true, updated: 1, services, containers: [{ service: "web", id: "w1", name: "shop-web-1", image: "nginx:1", state: "running", status: "Up" }] }] });
cmpOpen("shop"); file(); plan();
t("up to date: Apply is off, and the button is there, named", () => {
  eq([cmpCanApply(), pull()?.title || pull()?.getAttribute("aria-label")], [false, tr("Pull newer images and recreate what changed")], "the button");
});
t("a click applies the saved file with pull, once", () => {
  click(pull());
  eq(applies().map((s) => [s.name, s.value.text, s.value.base, s.value.pull]), [["shop", TEXT, "h1", true]], "sent");
  eq([cmp.applying?.name, !!pull()], ["shop", false], "applying, and no button meanwhile");
  cmpApply(true);
  eq(applies().length, 1, "a second one isn't sent");
});
t("a pull that failed says so and leaves nothing unapplied", () => {
  kiri.on({ type: "composeapply", name: "shop", done: true, ok: false, saved: true, hash: "h1", error: "no such host" });
  eq([cmp.applying, cmp.unapplied], [null, null], "over");
  eq(document.body.textContent.includes(tr("Couldn't apply {name}: {error}", { name: "shop", error: "no such host" })), true, "the toast");
  file(); plan();
  eq(!!pull(), true, "the button is back");
});
t("a pull that failed keeps an earlier Apply's failure", () => {
  cmp.unapplied = { name: "shop", error: "port taken", hash: "h1" };
  cmpApply(true);
  kiri.on({ type: "composeapply", name: "shop", done: true, ok: false, saved: true, hash: "h1", error: "no such host" });
  eq(cmp.unapplied?.name, "shop", "still unapplied");
  cmp.unapplied = null; file(); plan();
});
t("an edit typed in the file takes the button away; Apply itself sends no pull", () => {
  click(document.querySelector('[data-cmptab="file"]'));
  const ta = $("cmp-ta"); ta.value = TEXT.replace("nginx:1", "nginx:2"); ta.dispatchEvent(new Event("input", { bubbles: true }));
  eq([cmpDirty(), !!pull()], [true, false], "edited");
  plan(); sent.length = 0; cmpApply();
  eq(applies().map((s) => "pull" in s.value), [false], "a plain Apply");
});
report(R);
