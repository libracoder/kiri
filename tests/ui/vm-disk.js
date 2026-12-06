// parity: macos windows linux
const results = [];
const t = (name, check) => {
  try { check(); results.push("PASS " + name); }
  catch (error) { results.push("FAIL " + name + ": " + error.message); }
};
const eq = (actual, expected, label) => {
  if (actual !== expected) throw new Error(label + ": got " + actual + ", expected " + expected);
};
t("the sidebar shows used disk space and its share of capacity", () => {
  const meter = document.getElementById("vm-disk-meter");
  const label = document.getElementById("vm-disk");
  kiri.on({ type: "vmdisk", used: 21e9, capacity: 64e9 });
  eq(meter.style.width, "32.8%", "used share");
  eq(label.textContent.replace(/\s/g, " "), "21.0 GB / 64.0 GB", "used and capacity");
  kiri.on({ type: "vmdisk" });
  eq(label.textContent, "—", "unavailable");
});
report(results);
