// parity: macos windows linux
// The sidebar's Compose and USB entries, each with a two-digit count, in each of the 42 languages: neither carries
// a Beta or New label tag (nor do their page titles), Machines carries its Beta tag without clipping, their names
// stay whole beside their counts, and navTags() still hides any tag added beside a label that doesn't fit.
const R = [];
const t = (name, fn) => { try { fn(); R.push("PASS " + name); } catch (e) { R.push("FAIL " + name + ": " + e.message); } };
ui.vm = "running";
const ctrs = Array.from({ length: 26 }, (_, i) => ({ Id: "c" + i, Names: [`/p${i}-web-1`], Image: "nginx", State: "running", Status: "Up 1 hour", Created: 1, Ports: [],
  Labels: { "com.docker.compose.project": "p" + i, "com.docker.compose.service": "web" } }));
kiri.on({ type: "lists", containers: ctrs, images: [], volumes: [], networks: [] });
kiri.on({ type: "usb", devices: Array.from({ length: 12 }, (_, i) => ({ key: "0x0" + i, name: "Dongle " + i, state: "kiri" })) });
const entry = (v) => { const b = document.querySelector(`nav button[data-view="${v}"]`); return { b, lbl: b.querySelector(".lbl"), tag: b.querySelector(".beta"), count: b.querySelector(".count") }; };
const strayNavTags = () => [...document.querySelectorAll("nav .new, nav .beta, .beta.new")].filter((el) => !el.matches('nav button[data-view="machines"] > .beta'));

t("only Machines shows a Beta tag in the sidebar; Compose and USB have none", () => {
  const stray = strayNavTags()[0];
  if (stray) throw new Error(stray.outerHTML);
  const mtag = entry("machines").tag;
  if (!mtag || mtag.textContent !== "Beta") throw new Error("missing Machines Beta tag");
  show("compose");
  if (document.querySelector("#title .beta") || $("title").textContent !== "Compose") throw new Error("compose title: " + $("title").innerHTML);
  show("usb");
  if (document.querySelector("#title .beta") || $("title").textContent !== tr("USB")) throw new Error("usb title: " + $("title").innerHTML);
});

for (const [id] of LANGS) t(`${id}: Compose and USB whole beside their counts with no Beta tag`, () => {
  prefs.lang = id; setLang(id); setLang(id); render();
  if (LANG !== id) throw new Error("the window isn't in " + id);
  const stray = strayNavTags()[0];
  if (stray) throw new Error("unexpected sidebar tag: " + stray.outerHTML);
  for (const [v, n] of [["compose", "26"], ["usb", "12"]]) {
    const { b, lbl, tag, count } = entry(v);
    if (tag) throw new Error(`${v} still has tag ${tag.outerHTML}`);
    if (count.textContent !== n) throw new Error(`${v} count ${count.textContent}`);
    if (lbl.scrollWidth > lbl.clientWidth) throw new Error(`${v} "${lbl.textContent}" cut: ${lbl.scrollWidth} > ${lbl.clientWidth}`);
    if (v === "compose" && lbl.textContent !== "Compose") throw new Error(lbl.textContent);
    const r = (el) => el.getBoundingClientRect(), box = r(b);
    for (const el of [lbl, count]) if (el.offsetWidth && (r(el).left < box.left - 0.5 || r(el).right > box.right + 0.5)) throw new Error(`${v} ${el.className} leaves the entry`);
  }
  const m = entry("machines");
  if (m.lbl.scrollWidth > m.lbl.clientWidth) throw new Error(`machines "${m.lbl.textContent}" cut: ${m.lbl.scrollWidth} > ${m.lbl.clientWidth}`);
  const r = (el) => el.getBoundingClientRect(), box = r(m.b);
  for (const el of [m.lbl, m.tag, m.count]) if (el && el.offsetWidth && (r(el).left < box.left - 0.5 || r(el).right > box.right + 0.5)) throw new Error(`machines ${el.className} leaves the entry`);
});

t("navTags() hides a tag when a sidebar label lacks room for both", () => {
  prefs.lang = "en"; setLang("en"); render();
  const { lbl, count } = entry("compose");
  const tag = document.createElement("span");
  tag.className = "beta";
  tag.textContent = "Tag";
  count.before(tag);
  const was = lbl.textContent;
  try {
    navTags();
    if (tag.classList.contains("gone")) throw new Error("short label hid tag");
    lbl.textContent = "Very Long Section Name That Overflows";
    navTags();
    if (!tag.classList.contains("gone") || tag.offsetWidth !== 0) throw new Error("overflowing label kept tag visible");
  } finally {
    lbl.textContent = was;
    tag.remove();
  }
});

report(R);
