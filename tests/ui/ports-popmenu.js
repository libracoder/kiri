// parity: macos windows linux
// window: 760x480
// A container with several published ports shows the first and "+N", a button
// whose menu lists all of them, so any port can be opened or copied from the
// container list without opening the detail view (#1204). The menu opens on a
// press, not on hover, and the button stays whole in a narrow Ports column.
const R = [];
const t = (name, fn) => { try { fn(); R.push("PASS " + name); } catch (e) { R.push("FAIL " + name + ": " + e.message); } };
const eq = (a, b, m) => { if (JSON.stringify(a) !== JSON.stringify(b)) throw new Error(m + ": got " + JSON.stringify(a) + " want " + JSON.stringify(b)); };

const now = Math.floor(Date.now() / 1000);
ui.vm = "running";
kiri.on({
  type: "lists",
  containers: [
    {
      Id: "one", Names: ["/single-port"], Image: "nginx:alpine", State: "running", Status: "Up 1 hour", Created: now - 60,
      Ports: [{ IP: "0.0.0.0", PublicPort: 8081, PrivatePort: 80, Type: "tcp" }],
      Labels: {},
    },
    {
      Id: "multi", Names: ["/multi-port"], Image: "app:dev", State: "running", Status: "Up 1 hour", Created: now - 30,
      Ports: [
        { IP: "0.0.0.0", PublicPort: 8080, PrivatePort: 80, Type: "tcp" },
        { IP: "::", PublicPort: 8080, PrivatePort: 80, Type: "tcp" },
        { IP: "0.0.0.0", PublicPort: 8443, PrivatePort: 443, Type: "tcp" },
        { IP: "0.0.0.0", PublicPort: 9090, PrivatePort: 9000, Type: "tcp" },
      ],
      Labels: {},
    },
  ],
  images: [], volumes: [], networks: [],
});
show("containers");

const row = (id) => document.querySelector(`tr[data-key="${id}"]`);

t("single-port container renders no popmenu trigger", () => {
  eq(!!row("one").querySelector("[data-portmenu]"), false, "no wrapper");
  eq(!!row("one").querySelector(".port-more"), false, "no +N more");
  eq(row("one").querySelector("a.port").textContent, "8081→80", "first port");
});

t("multi-port container shows first port and +2", () => {
  eq(!!row("multi").querySelector('[data-portmenu="multi"]'), true, "wrapper");
  eq(row("multi").querySelector("a.port").textContent, "8080→80", "first port");
  const more = row("multi").querySelector(".port-more");
  eq(more.textContent, "+2", "+2 label");
  eq([more.getAttribute("aria-label"), more.title], ["+2 more", "+2 more"], "its words for a reader and the tooltip");
  eq([more.getAttribute("aria-haspopup"), more.getAttribute("aria-expanded")], ["menu", "false"], "a closed menu button");
});

t("in a narrow Ports column the port gives way, never +2", () => {
  const cell = row("multi").querySelector('[data-portmenu="multi"]').closest("td"), more = cell.querySelector(".port-more");
  const pad = parseFloat(getComputedStyle(cell).paddingRight);
  eq(more.getBoundingClientRect().right <= cell.getBoundingClientRect().right - pad + 0.5, true, `+2 inside its cell (${Math.round(cell.getBoundingClientRect().width)}px wide)`);
  eq(more.scrollWidth <= more.clientWidth, true, "+2 not cut");
});

t("hovering the ports opens nothing", () => {
  const wrap = row("multi").querySelector('[data-portmenu="multi"]');
  wrap.dispatchEvent(new MouseEvent("mouseover", { bubbles: true }));
  eq(!!$("port-pop"), false, "no menu on hover");
});

t("pressing +2 lists every published port once, and Change ports", () => {
  const more = row("multi").querySelector(".port-more");
  more.click();
  const pop = $("port-pop");
  eq(!!pop, true, "popmenu exists");
  const labels = [...pop.querySelectorAll(".port-go .p")].map((el) => el.textContent);
  eq(labels, ["8080→80", "8443→443", "9090→9000"], "all ports listed");
  eq(pop.querySelector(".hd").textContent, "Ports3", "heading and count");
  eq(pop.querySelector(".port-foot button").textContent, "Change ports", "foot");
  eq(more.getAttribute("aria-expanded"), "true", "button says it's open");
  eq(document.activeElement, pop.querySelector(".port-go"), "focus on the first port");
  more.click();
  eq(!!$("port-pop"), false, "a second press closes it");
  eq(more.getAttribute("aria-expanded"), "false", "button says it's closed");
  more.click();
});

t("clicking a port in popmenu opens its URL and closes the menu", () => {
  sent.length = 0;
  const btn = [...$("port-pop").querySelectorAll(".port-go")].find((el) => el.dataset.open === "http://localhost:8443");
  btn.click();
  eq(sent.filter((m) => m.cmd === "open").map((m) => m.name), ["http://localhost:8443"], "open sent");
  eq(!!$("port-pop"), false, "menu closed");
});

t("clicking +N more opens popmenu without navigating to detail, and copy copies URL", () => {
  sent.length = 0;
  row("multi").querySelector(".port-more").click();
  eq(ui.detail, null, "stayed on list");
  const pop = $("port-pop");
  eq(!!pop, true, "popmenu opened");
  const copy = [...pop.querySelectorAll(".port-copy")].find((el) => el.dataset.copy === "http://localhost:9090");
  copy.click();
  eq(sent.filter((m) => m.cmd === "copy").map((m) => m.name), ["http://localhost:9090"], "copy sent");
  eq(!!document.querySelector(".copied-tip"), true, "copied tip shown");
  eq(!!$("port-pop"), true, "menu stays open after copy");
});

t("Escape closes popmenu and returns focus to +N more", () => {
  document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
  eq(!!$("port-pop"), false, "menu closed");
  eq(document.activeElement, row("multi").querySelector(".port-more"), "focus restored");
  eq(row("multi").querySelector(".port-more").getAttribute("aria-expanded"), "false", "button says it's closed");
});

t("Change ports opens the container's Ports dialog", () => {
  row("multi").querySelector(".port-more").click();
  $("port-pop").querySelector(".port-foot button").click();
  eq(!!$("port-pop"), false, "menu closed");
  eq(!!$("ports-form"), true, "Ports dialog open");
  eq([...document.querySelectorAll("#ports-form .port-row")].length >= 3, true, "with its ports");
  document.querySelector(".scrim")?.remove();
});

report(R);
