// An image whose only name is its own ID (loaded by its digest): the page
// goes by the ID's first 12, never the 64 characters, and never in the
// heading's bold. An image with no date says nothing about when it was made.
const R = [];
const t = (name, fn) => { try { fn(); R.push("PASS " + name); } catch (e) { R.push("FAIL " + name + ": " + e.message); } };
const eq = (a, b, m) => { if (JSON.stringify(a) !== JSON.stringify(b)) throw new Error(m + ": got " + JSON.stringify(a) + " want " + JSON.stringify(b)); };
const ID = "sha256:4f8a0a5b532b4da3876e04430f8dfc5442db05cc1f0e702f6a0e4da0fb11bdd4", S = "4f8a0a5b532b";
const D = "sha256:a1ed56cfb0e7b93589bdf97c8cd566405a265939e3620fc4f5de89adff580ae5";
kiri.on({ type: "lists", volumes: [], networks: [], containers: [],
  images: [{ Id: ID, RepoTags: [ID], RepoDigests: ["sha256@" + ID], Size: 3584, Created: 0 },
    { Id: "sha256:" + "cd".repeat(32), RepoTags: ["kindest/node@" + D], Size: 5e8, Created: Date.now() / 1000 - 86400 * 3 }] });
show("images");
t("the list: no name, untagged, its short ID, and no made-up age", () => {
  const r = document.querySelector(`#content tr[data-key="${S}"]`);
  eq([r.querySelector(".name .link").textContent, r.querySelector(".tag").textContent, r.querySelector(".col-id .sel").textContent, r.querySelector(".col-created").textContent],
    ["<none>", "untagged", S, ""], "row");
  eq(r.querySelector("[data-pull]").disabled, true, "nothing to pull by");
});
t("its page: the short ID as the name, set as an ID, the whole one on hover and on Copy", () => {
  openImage(S);
  const crumb = $("title").querySelector(".crumb > span:last-child"), h = $("content").querySelector(".dhead .who b");
  eq([crumb.textContent, crumb.title, !!crumb.querySelector(".idname")], [S, ID, true], "crumb");
  eq([h.textContent.trim(), h.title, h.querySelector("[data-copy]").dataset.copy], [S, ID, ID], "heading");
  for (const el of [crumb.querySelector(".idname"), h.querySelector(".idname")]) {
    const cs = getComputedStyle(el);
    eq([cs.fontWeight, /mono/i.test(cs.fontFamily)], ["500", true], "an ID, not a bold name");
  }
  eq($("content").querySelector(".dhead").textContent.includes(ID.slice(7)), false, "the 64 characters are not in the head");
});
t("the line under it: untagged and the size, the ID said once, no age from 1970", () => {
  const sub = $("content").querySelector(".dhead .who .muted").textContent.trim();
  eq(sub, "untagged · 3.6 KB", "sub line");
  eq($("content").querySelector(".dhead [data-pull]").disabled, true, "Pull is off");
});
t("the whole ID is on the Layers tab, first under How it runs, with a copy button", () => {
  kiri.on({ type: "imagelayers", name: S, images: [{ platform: "linux/arm64", size: 3584, layers: [{ by: "ADD rootfs", size: 3584, digest: "sha256:" + "ef".repeat(32) }], config: {} }] });
  const line = $("content").querySelector(".bl-cfg > div:not(.bl-lhead)");
  eq([line.firstElementChild.textContent, line.querySelector(".sel").textContent, line.querySelector("[data-copy]").dataset.copy], ["ID", ID, ID], "ID line");
  eq(line.getBoundingClientRect().right <= $("content").getBoundingClientRect().right, true, "it wraps inside the panel");
});
t("opened by its whole ID (a container's image link), the page is the same", () => {
  openImage(ID);
  eq($("title").querySelector(".crumb > span:last-child").textContent, S, "crumb");
});
t("Security: the scan card and the scan dialog name it the short way", () => {
  openImage(S); ui.imgd.tab = "security"; render();
  kiri.on({ type: "scanhistory", name: ID, scans: [] });
  const b = $("content").querySelector(".sc-introtop b");
  eq([b.textContent, b.querySelector(".idname").textContent], [`Scan ${S} for known vulnerabilities`, S], "card");
});
t("a digest reference is cut short in the scan card too", () => {
  openImage("kindest/node@" + D); ui.imgd.tab = "security"; render();
  kiri.on({ type: "scanhistory", name: "sha256:" + "cd".repeat(32), scans: [] });
  eq($("content").querySelector(".sc-introtop b").textContent, "Scan kindest/node@sha256:a1ed56cf for known vulnerabilities", "card");
  eq($("content").querySelector(".dhead .who .muted").textContent.includes("made 3 days ago"), true, "a real date still shows");
});
report(R);
