// parity: macos windows linux
// window: 760x480
// A running container's ⋯ menu offers "Open in Terminal" directly from the
// container list and detail header, without switching to the Terminal tab
// first (#1076). Stopped and paused containers omit it.
const R = [];
const t = (name, fn) => { try { fn(); R.push("PASS " + name); } catch (e) { R.push("FAIL " + name + ": " + e.message); } };
const eq = (a, b, m) => { if (JSON.stringify(a) !== JSON.stringify(b)) throw new Error(m + ": got " + JSON.stringify(a) + " want " + JSON.stringify(b)); };
const menuLabels = () => [...document.querySelectorAll(".menu button")].map((b) => b.textContent);

const now = Math.floor(Date.now() / 1000);
ui.vm = "running";
kiri.on({
  type: "lists",
  containers: [
    { Id: "c-run", Names: ["/web"], Image: "nginx:alpine", State: "running", Status: "Up 1 hour", Created: now - 60, Ports: [], Labels: {} },
    { Id: "c-pause", Names: ["/worker"], Image: "python:3.12", State: "paused", Status: "Up 1 hour (Paused)", Created: now - 50, Ports: [], Labels: {} },
    { Id: "c-stop", Names: ["/db"], Image: "postgres:16", State: "exited", Status: "Exited (0)", Created: now - 40, Ports: [], Labels: {} },
  ],
  images: [], volumes: [], networks: [],
});
show("containers");

t("running container ⋯ menu includes Open in Terminal and sends terminal command", () => {
  sent.length = 0;
  document.querySelector('#content tr[data-key="c-run"] [data-more]').click();
  eq(menuLabels().includes("Open in Terminal"), true, "menu has Open in Terminal");
  const item = [...document.querySelectorAll(".menu button")].find((b) => b.dataset.terminal === "web");
  eq(!!item, true, "item has data-terminal=web");
  item.click();
  eq(sent.filter((m) => m.cmd === "terminal").map((m) => m.name), ["web"], "terminal sent");
  eq(!!document.querySelector(".menu"), false, "menu closed");
});

t("paused and stopped containers omit Open in Terminal", () => {
  document.querySelector('#content tr[data-key="c-pause"] [data-more]').click();
  eq(menuLabels().includes("Open in Terminal"), false, "paused omits it");
  closeMenu();
  document.querySelector('#content tr[data-key="c-stop"] [data-more]').click();
  eq(menuLabels().includes("Open in Terminal"), false, "stopped omits it");
  closeMenu();
});

t("detail header ⋯ menu opens terminal for running container from Overview tab", () => {
  openDetail("c-run");
  sent.length = 0;
  document.querySelector('.dacts [data-more="c-run"]').click();
  const item = [...document.querySelectorAll(".menu button")].find((b) => b.dataset.terminal === "web");
  eq(!!item, true, "detail menu has Open in Terminal");
  item.click();
  eq(sent.filter((m) => m.cmd === "terminal").map((m) => m.name), ["web"], "terminal sent from detail");
});

report(R);
