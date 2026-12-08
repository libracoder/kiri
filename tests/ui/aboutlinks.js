// parity: macos windows linux
// Settings → About, the Community row: the forum first, then Discord and X.
// Each is a link the app opens in the browser (weburl.rs allows exactly
// these addresses). Run with scripts/ui-test.py.
const R = [];
const t = (name, fn) => { try { fn(); R.push("PASS " + name); } catch (e) { R.push("FAIL " + name + ": " + e.message); } };
const eq = (a, b, m) => { if (JSON.stringify(a) !== JSON.stringify(b)) throw new Error(m + ": got " + JSON.stringify(a) + " want " + JSON.stringify(b)); };
const row = () => [...document.querySelectorAll(".about dl dt")].find((x) => x.textContent.trim() === "Community")?.nextElementSibling;

kiri.on({ type: "about", app: "0.3.1", running: true, engine: "0.3.1", api: "1.47", kernel: "6.12", cpus: 4, memory: 8e9, awake: true });
show("settings");
document.querySelector('[data-stab="about"]').click();

t("Community lists the forum first, then Discord and X", () => {
  const links = [...row().querySelectorAll("a")];
  eq(links.map((a) => a.textContent.trim()), ["Forum", "Discord", "@runkiri"], "the links, in order");
  eq(links.map((a) => a.dataset.openSite), ["https://runkiri.com/forum", "https://discord.gg/K5A8wuqcC", "https://x.com/runkiri"], "where they go");
  eq(row().textContent.replace(/\s+/g, " ").trim(), "Forum · Discord · @runkiri", "a dot between each");
  for (const a of links) R.push(`ITEM about community: ${a.textContent.trim()}`);
});

t("the forum has its own mark, drawn in the page: nothing to load", () => {
  const a = row().querySelector("a");
  eq(a.querySelector("svg.soc-i path")?.getAttribute("d"), PH.usersthree, "the people mark");
  eq(row().querySelectorAll("img, image, [src], [href]").length, 0, "no picture or address to load");
});

t("pressing Forum asks the app to open the forum, and nothing else", () => {
  sent.length = 0;
  row().querySelector("a").click();
  eq(sent.filter((x) => x.type === "open").map((x) => x.name), ["https://runkiri.com/forum"], "one address, the forum's");
});

report(R);
