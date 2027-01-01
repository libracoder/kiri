// window: 1200x760
// Grey theme, wider carded Settings, Sidebar toggles, and macOS 26+ Liquid Glass.
const R = [];
const t = (name, fn) => { try { fn(); R.push("PASS " + name); } catch (e) { R.push("FAIL " + name + ": " + e.message); } };
const eq = (a, b, m) => { if (JSON.stringify(a) !== JSON.stringify(b)) throw new Error(m + ": got " + JSON.stringify(a) + " want " + JSON.stringify(b)); };

t("Appearance groups settings into four cards and other Settings panes card their rows", () => {
  prefs.tab = "appearance"; show("settings");
  const heads = [...document.querySelectorAll(".pane.apw > h4.apg")].map((h) => h.textContent.trim());
  eq(heads, ["Theme", "Window", "Sidebar", "Lists and text"], "group headings");
  eq(document.querySelectorAll(".pane.apw > .apc").length, 4, "four cards");
  eq(!!document.querySelector(".pane .seg .segslide"), true, "sliding segmented pill seated");

  prefs.tab = "general"; show("settings");
  eq(document.querySelector(".settings-body .pane").classList.contains("carded"), true, "general pane carded");
  if (document.querySelectorAll(".settings-body .pane > .apc").length < 1) throw new Error("expected .apc card in General");
});

t("Grey theme applies neutral grey palette and saves theme=grey", () => {
  prefs.tab = "appearance"; show("settings");
  sent.length = 0;
  document.querySelector('[data-theme-pick="grey"]').click();
  eq(document.documentElement.dataset.theme, "dark", "dark scheme for grey");
  eq(document.documentElement.dataset.tone, "grey", "grey tone");
  eq(getComputedStyle(document.documentElement).getPropertyValue("--bg").trim().toLowerCase(), "#1d2022", "grey bg token");
  eq(sent.filter((x) => x.type === "setpref").map((x) => [x.name, x.value]), [["theme", "grey"]], "saved theme=grey");

  document.querySelector('[data-theme-pick="dark"]').click();
  eq(document.documentElement.dataset.tone, undefined, "grey tone cleared on dark");
});

t("Sidebar toggles show and hide Kubernetes, Machines, and USB", () => {
  prefs.tab = "appearance"; show("settings");
  sent.length = 0;
  // Hide Machines and USB
  document.querySelector('[data-ap-side="machines"]').click();
  eq(document.documentElement.classList.contains("nomachines"), true, "nomachines class");
  eq(getComputedStyle(document.querySelector('nav [data-view="machines"]')).display, "none", "machines nav hidden");
  document.querySelector('[data-ap-side="usb"]').click();
  eq(document.documentElement.classList.contains("nousb"), true, "nousb class");
  eq(getComputedStyle(document.querySelector('nav [data-view="usb"]')).display, "none", "usb nav hidden");

  // Pin Kubernetes visible, then hide it again
  document.querySelector('[data-ap-side="k8s"]').click();
  eq(document.getElementById("k8s-nav").hidden, false, "k8s shown when toggled on");
  document.querySelector('[data-ap-side="k8s"]').click();
  eq(document.getElementById("k8s-nav").hidden, true, "k8s hidden when toggled off");

  // Restore Machines and USB
  document.querySelector('[data-ap-side="machines"]').click();
  document.querySelector('[data-ap-side="usb"]').click();
  eq(document.documentElement.classList.contains("nomachines"), false, "machines restored");
  eq(document.documentElement.classList.contains("nousb"), false, "usb restored");
});

t("Liquid Glass toggles data-look=g and glass strength on macOS 26+ and stays disabled on older macOS", () => {
  prefs.tab = "appearance"; show("settings");
  if (!WIN && !LINUX) {
    // Older macOS (glassCapable false): switch is disabled and data-look is unset
    const swOff = document.querySelector("[data-ap-glass]");
    eq(!!swOff, true, "Liquid Glass row exists on macOS");
    eq(swOff.disabled, true, "disabled when glassCapable is false");
    eq(document.documentElement.dataset.look, undefined, "no data-look when incapable");

    // macOS 26+ (glassCapable true): Liquid Glass defaults on and exposes Glass strength slider
    kiri.on({ type: "prefs", prefs: { theme: "dark" }, glassCapable: true });
    eq(document.documentElement.dataset.look, "g", "data-look=g active on macOS 26+");
    eq(document.querySelector("[data-ap-glass]").disabled, false, "enabled on macOS 26+");
    eq(document.querySelector("[data-ap-glass]").getAttribute("aria-checked"), "true", "checked by default");
    const slider = document.getElementById("ap-str-in");
    eq(!!slider, true, "Glass strength slider shown when glass is on");

    eq(slider.value, "5", "strength starts at 5");
    eq(document.documentElement.style.getPropertyValue("--glass").trim(), "5", "--glass starts at 5");

    sent.length = 0;
    slider.value = "40";
    slider.dispatchEvent(new Event("input", { bubbles: true }));
    eq(document.documentElement.style.getPropertyValue("--glass").trim(), "40", "--glass updated on input");
    slider.dispatchEvent(new Event("change", { bubbles: true }));
    eq(sent.filter((x) => x.type === "setpref").map((x) => [x.name, x.value]), [["glassStrength", 40]], "saved glassStrength");

    sent.length = 0;
    document.querySelector("[data-ap-glass]").click();
    eq(document.documentElement.dataset.look, undefined, "data-look cleared when turned off");
    eq(document.getElementById("ap-str-in"), null, "Glass strength hidden when glass is off");
    eq(sent.filter((x) => x.type === "setpref").map((x) => [x.name, x.value]), [["macGlass", false]], "saved macGlass=false");
  }
});

t("the Sidebar rows wear plain icons, and tiles only with Liquid Glass on", () => {
  prefs.tab = "appearance"; show("settings");
  const css = (sel, prop) => getComputedStyle(document.querySelector(sel))[prop], clear = "rgba(0, 0, 0, 0)";
  if (!WIN && !LINUX) kiri.on({ type: "prefs", prefs: { theme: "dark", macGlass: false }, glassCapable: true });
  const muted = css(".apc .pref .d", "color");
  for (const k of ["k8s", "machines", "usb"]) {
    eq(css(`.tile.apt.${k}`, "backgroundColor"), clear, `${k}: no tile`);
    eq(css(`.tile.apt.${k}`, "color"), muted, `${k}: no colour of its own`);
  }
  eq(css(".gcap.nav", "display"), "none", "no glass shapes in the top bar");
  eq(document.querySelector(".tile.apt.k8s path").getAttribute("d"), K8S_LOGO, "Kubernetes wears its own logo");
  if (WIN || LINUX) return;
  kiri.on({ type: "prefs", prefs: { theme: "dark", macGlass: true }, glassCapable: true });
  if (css(".tile.apt.k8s", "backgroundColor") === clear) throw new Error("no tile with glass on");
});

t("Liquid Glass: one shape per top bar group, and a selected row leaves its icon alone", () => {
  if (WIN || LINUX) return;
  kiri.on({ type: "prefs", prefs: { theme: "dark", macGlass: true }, glassCapable: true });
  show("containers");
  const box = (sel) => document.querySelector(sel).getBoundingClientRect(), css = (sel, prop) => getComputedStyle(document.querySelector(sel))[prop];
  for (const [cap, first, last] of [[".gcap.nav", "#nav-back", "#nav-fwd"], [".gcap.acts", ".strip .sb:has(+ #strip-settings)", "#tacct"]]) {
    const c = box(cap), a = box(first), b = box(last);
    if (Math.abs(c.left - a.left) > 1 || Math.abs(c.right - b.right) > 1) throw new Error(`${cap} ${c.left}-${c.right} holds ${a.left}-${b.right}`);
    eq(css(first, "backgroundColor"), "rgba(0, 0, 0, 0)", `${first} draws no shape of its own`);
    eq(css(cap, "pointerEvents"), "none", `${cap} lets clicks through`);
  }
  // The icon keeps the colour it has when its row isn't the selected one.
  const icon = 'nav [data-view="containers"] svg.i', on = css(icon, "color");
  eq(css('nav [data-view="containers"]', "backgroundColor"), "rgb(13, 110, 253)", "the row turns blue");
  show("images");
  eq(css(icon, "color"), on, "same icon colour selected or not");
  // Every icon has its own colour in the light theme too.
  const colours = (theme) => { kiri.on({ type: "prefs", prefs: { theme, macGlass: true }, glassCapable: true }); return ["containers", "compose", "images", "volumes", "builds", "usb"].map((v) => css(`nav [data-view="${v}"] svg.i`, "color")); };
  const dark = colours("dark"), light = colours("light");
  eq(light, dark, "same icon colours in light and dark");
  eq(new Set(dark).size, 6, "each its own");
  kiri.on({ type: "prefs", prefs: { theme: "dark", macGlass: true }, glassCapable: true });
  // Folded, the whole tile is blue with a white icon.
  show("containers"); document.body.classList.add("rail");
  eq([css(icon, "backgroundColor"), css(icon, "color")], ["rgba(0, 0, 0, 0)", "rgb(255, 255, 255)"], "folded, selected");
  document.body.classList.remove("rail");
});

t("Liquid Glass: list headers blur the rows that scroll under them", () => {
  if (WIN || LINUX) return;
  kiri.on({ type: "prefs", prefs: { theme: "dark", macGlass: true }, glassCapable: true });
  const h = document.createElement("table"); h.innerHTML = "<thead><tr><th>Name</th></tr></thead>"; document.querySelector("main").append(h);
  const st = getComputedStyle(h.querySelector("th"));
  if (!/blur/.test(st.backdropFilter || st.webkitBackdropFilter || "")) throw new Error("no blur");
  h.remove();
});

t("Off/On settings are one switch, and a click anywhere on it flips the setting", () => {
  if (!WIN && !LINUX) kiri.on({ type: "prefs", prefs: { theme: "dark", macGlass: false, stopOnQuit: false }, glassCapable: true });
  prefs.tab = "general"; show("settings");
  const at = () => { const sw = document.querySelector("[data-stopquit]").closest(".sqrail"), b = sw.getBoundingClientRect(); return { sw, w: Math.round(b.width), h: Math.round(b.height), left: document.elementFromPoint(b.left + 5, b.top + b.height / 2), right: document.elementFromPoint(b.right - 5, b.top + b.height / 2) }; };
  let s = at();
  eq([s.w, s.h, s.sw.dataset.on, s.sw.querySelectorAll(".segslide").length], [38, 20, "false", 0], "one switch, off");
  eq([s.left.dataset.stopquit, s.right.dataset.stopquit], ["1", "1"], "off: both ends turn it on");
  sent.length = 0; s.left.click(); s = at();
  eq(sent.filter((m) => m.name === "stopOnQuit").map((m) => m.value), [true], "turned on");
  eq([s.sw.dataset.on, s.left.dataset.stopquit, s.right.dataset.stopquit], ["true", "0", "0"], "on: both ends turn it off");
  s.right.click();
  eq(at().sw.dataset.on, "false", "off again");
});

t("the top bar's glass can be drawn again in place, for when the window changes theme", () => {
  const caps = () => [...document.querySelectorAll(".strip > .gcap")], where = () => caps().map((c) => [c.className, c.nextElementSibling?.className]);
  const old = caps(), at = where();
  redrawGlass();
  eq(caps().some((c) => old.includes(c)), false, "new shapes");
  eq(where(), at, "same shapes, same places");
});

t("the top strip still drags and zooms the window while a launch or modal scrim is open", () => {
  const scrim = document.createElement("div");
  scrim.className = "scrim langstep";
  let dismissed = false;
  scrim.addEventListener("click", (ev) => { if (ev.target === scrim) dismissed = true; });
  document.body.append(scrim);
  try {
    sent.length = 0;
    scrim.dispatchEvent(new MouseEvent("mousedown", { bubbles: true, cancelable: true, button: 0, detail: 1, clientX: 260, clientY: 16 }));
    eq(sent.map((m) => m.type), ["drag"], "mousedown in top strip over scrim starts window drag");

    sent.length = 0;
    scrim.dispatchEvent(new MouseEvent("dblclick", { bubbles: true, cancelable: true, button: 0, detail: 2, clientX: 260, clientY: 16 }));
    eq(sent.map((m) => m.type), ["zoom"], "dblclick in top strip over scrim zooms window");

    scrim.dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true, button: 0, detail: 1, clientX: 260, clientY: 16 }));
    eq(dismissed, false, "click in top strip does not dismiss modal");

    sent.length = 0;
    scrim.dispatchEvent(new MouseEvent("mousedown", { bubbles: true, cancelable: true, button: 0, detail: 1, clientX: 260, clientY: 200 }));
    eq(sent.map((m) => m.type), [], "mousedown below strip does not start drag");

    scrim.dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true, button: 0, detail: 1, clientX: 260, clientY: 200 }));
    eq(dismissed, true, "click below strip still dismisses modal");
  } finally {
    scrim.remove();
  }
});

t("window drag releases press.down and Settings updates keep tab nodes intact for single-click navigation", () => {
  prefs.tab = "appearance"; show("settings");
  const gpuTab = document.querySelector('.settings .tabs button[data-stab="gpu"]');
  // Live settings refresh must keep the Settings sidebar tab nodes intact in place.
  kiri.on({ type: "fonts", families: ["Inter", "SF Pro"], mono: ["Menlo"] });
  eq(document.querySelector('.settings .tabs button[data-stab="gpu"]'), gpuTab, "Settings tab node stays mounted across live refresh");

  // Dragging the window strip must not leave press.down stuck true when mouse-up is swallowed by AppKit.
  const dragEl = document.querySelector("#strip .drag");
  dragEl.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true, button: 0, buttons: 1 }));
  dragEl.dispatchEvent(new MouseEvent("mousedown", { bubbles: true, cancelable: true, button: 0, detail: 1 }));
  eq(press.down, false, "press.down cleared before native window drag");

  // Single click on Images from Settings switches immediately.
  document.querySelector('nav button[data-view="images"]').click();
  eq(ui.view, "images", "single click switches from Settings to Images");
  eq(document.querySelector("#title").textContent.trim(), "Images", "Images view rendered immediately");
});

report(R);
