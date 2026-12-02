// parity: macos windows linux
// The container's ⋯ menu opens the same local address as its address button.
show("containers");
const results = [];
for (const view of ["list", "detail"]) {
  if (view === "detail") document.querySelector('[data-detail="a1"]').click();
  const more = document.querySelector('[data-more="a1"]');
  const address = (view === "list" ? more.closest("tr") : document.querySelector(".dhead")).querySelector("[data-open]").dataset.open;
  more.click();
  const before = sent.length;
  document.querySelector(".menu [data-open]").click();
  const urls = sent.slice(before).filter((m) => m.cmd === "open").map((m) => m.name);
  if (urls.length === 1 && urls[0] === address && !document.querySelector(".menu")) {
    results.push("PASS Open from the " + view + " menu", "ITEM Open from the " + view + " menu");
  } else {
    results.push("FAIL Open from the " + view + " menu: expected " + address + ", got " + JSON.stringify(urls));
  }
}
report(results);
