// parity: macos windows linux
// window: 1100x700
// Overview's live cards draw their graphs: a line for CPU, memory and
// processes, and one each for network in and out. The page once had two
// functions named spark (this one and the Images list's sparkle), and the
// later one replaced the graph's, so every card showed its numbers over an
// empty chart, on a container and on a machine alike.
const R = [];
const t = (name, fn) => { try { fn(); R.push("PASS " + name); } catch (e) { R.push("FAIL " + name + ": " + e.message); } };
const eq = (a, b, m) => { if (JSON.stringify(a) !== JSON.stringify(b)) throw new Error(m + ": got " + JSON.stringify(a) + " want " + JSON.stringify(b)); };

const feed = (id, n) => {
  for (let i = 0; i < n; i++) {
    kiri.on({ type: "stats", id, cpu: 2 + (i % 5) * 3, cpus: 2, mem: 7e7 + i * 4e6, limit: 8.6e9, rx: 7e7 + i * 3e6, tx: 3e5 + i * 4e5, pids: 3 + (i % 2), read: 5e7, write: 3e8 });
  }
};
// What each card drew: how many lines, and how far the last one reaches.
const drawn = () => Object.fromEntries([...document.querySelectorAll(".statsrow .scard[data-chart]")].map((c) => {
  const lines = [...c.querySelectorAll('svg path[fill="none"]')];
  const box = lines[0]?.getBBox();
  return [c.dataset.chart, { lines: lines.length, wide: !!box && box.width > 5, tall: !!box && box.height > 1, text: c.querySelector("svg").textContent.trim() }];
}));
const want = (lines) => ({ lines, wide: true, tall: true, text: "" });

t("a container's Overview draws a graph in every card", () => {
  show("containers");
  openDetail("a1");
  feed("a1", 12);
  eq(ui.detail.stats.length, 12, "samples kept");
  eq(drawn(), { cpu: want(1), mem: want(1), net: want(2), pids: want(1) }, "graphs");
});

t("the network card's two lines are told apart: in solid, out dashed", () => {
  const [rx, tx] = document.querySelectorAll('.scard[data-chart="net"] svg path[fill="none"]');
  eq([rx.hasAttribute("stroke-dasharray"), tx.hasAttribute("stroke-dasharray")], [false, true], "dashes");
  eq(rx.getAttribute("stroke") === tx.getAttribute("stroke"), false, "same colour");
});

t("a machine's Overview draws the same graphs", () => {
  kiri.on({ type: "lists", containers: [
    ...ui.containers,
    { Id: "m1", Names: ["/machine-dev"], Image: "ubuntu:24.04", State: "running", Status: "Up 3 hours", Created: Date.now() / 1000 - 10800, Ports: [], Labels: { "dev.kiri.machine": "dev", "dev.kiri.machine.distro": "ubuntu", "dev.kiri.machine.home": "local" } },
  ], images: [], volumes: [], networks: [] });
  show("machines");
  document.querySelector('tr[data-mrow="dev"]').click();
  feed("m1", 12);
  eq(ui.detail.id, "m1", "the machine's page is open");
  eq(drawn(), { cpu: want(1), mem: want(1), net: want(2), pids: want(1) }, "graphs");
  // The lists coming round again (every few seconds in the app) keeps them.
  kiri.on({ type: "lists", containers: ui.containers, images: [], volumes: [], networks: [] });
  feed("m1", 1);
  eq(drawn(), { cpu: want(1), mem: want(1), net: want(2), pids: want(1) }, "graphs after a refresh");
});

t("the Images list's sparkle is still its own function", () => {
  eq(typeof spark, "function", "spark");
  eq(spark.length, 0, "spark takes nothing: it is the sparkle, not the graph");
});
report(R);
