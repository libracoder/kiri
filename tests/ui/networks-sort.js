const R = [];
const t = (name, fn) => {
  try { fn(); R.push("PASS " + name); }
  catch (e) { R.push("FAIL " + name + ": " + e.message); }
};

kiri.on({
  type: "lists",
  containers: [
    { Id: "c1", Names: ["/web"], Image: "nginx", State: "running", NetworkSettings: { Networks: { zeta: { NetworkID: "n1" } } } },
    { Id: "c2", Names: ["/api"], Image: "node", State: "running", NetworkSettings: { Networks: { zeta: { NetworkID: "n1" } } } },
    { Id: "c3", Names: ["/db"], Image: "postgres", State: "exited", NetworkSettings: { Networks: { alpha: { NetworkID: "n2" } } } },
  ],
  images: [],
  volumes: [],
  networks: [
    { Id: "n1", Name: "zeta", Driver: "bridge", IPAM: { Config: [{ Subnet: "172.100.0.0/16" }] }, Created: "2026-01-10T00:00:00Z" },
    { Id: "n2", Name: "alpha", Driver: "overlay", IPAM: { Config: [{ Subnet: "172.18.0.0/16" }] }, Created: "2026-03-01T00:00:00Z" },
    { Id: "n3", Name: "host", Driver: "host", IPAM: { Config: [] }, Created: "1970-01-01T00:00:00Z" },
    { Id: "n4", Name: "beta", Driver: "bridge", IPAM: { Config: [{ Subnet: "10.0.0.0/24" }] }, Created: "2026-02-01T00:00:00Z" },
  ],
});
show("networks");

const order = () => [...document.querySelectorAll('#content tr[data-key]')].map((el) => el.dataset.key);
const clickSort = (key) => {
  const th = document.querySelector(`#content th[data-sort="${key}"][data-sortview="networks"]`);
  if (!th) throw new Error(`missing sortable header for ${key}`);
  th.click();
  return th;
};
const assertEq = (got, want, msg) => {
  if (JSON.stringify(got) !== JSON.stringify(want)) {
    throw new Error(`${msg}: got ${JSON.stringify(got)}, want ${JSON.stringify(want)}`);
  }
};

t("sorts networks by Name ascending then descending", () => {
  clickSort("name");
  assertEq(order(), ["n2", "n4", "n3", "n1"], "name asc");
  clickSort("name");
  assertEq(order(), ["n1", "n3", "n4", "n2"], "name desc");
});

t("sorts networks by Used by count descending then ascending", () => {
  clickSort("used");
  assertEq(order().slice(0, 2), ["n1", "n2"], "used desc top 2");
  clickSort("used");
  assertEq(order().slice(-2), ["n2", "n1"], "used asc bottom 2");
});

t("sorts networks by Subnet numerically and flips on second click", () => {
  clickSort("subnet");
  assertEq(order(), ["n3", "n4", "n2", "n1"], "subnet asc");
  clickSort("subnet");
  assertEq(order(), ["n1", "n2", "n4", "n3"], "subnet desc");
});

t("sorts networks by Created timestamp with epoch treated as oldest", () => {
  clickSort("created");
  assertEq(order(), ["n2", "n4", "n1", "n3"], "created desc");
  clickSort("created");
  assertEq(order(), ["n3", "n1", "n4", "n2"], "created asc");
});

t("sorts networks by Driver and preserves col-subnet class", () => {
  const subTh = document.querySelector('#content th[data-sort="subnet"]');
  if (!subTh || !subTh.classList.contains("col-subnet")) throw new Error("col-subnet class lost");
  clickSort("driver");
  assertEq(order().slice(0, 2), ["n2", "n3"], "driver desc");
  clickSort("driver");
  assertEq(order().slice(-2), ["n3", "n2"], "driver asc");
});

report(R);
