// parity: macos windows linux
// A container's local address comes from its dev.kiri.domain label (anyone's text), else Compose's service.project,
// else its name. Only a plain host name makes an address: a hostile label gives none at all, so no Open button, no
// address under the name, no chip in its page and no Open in its ⋯ menu; and it never reaches the HTML as markup.
// When HTTPS is on, names the TLS side refuses ("_", label-edge "-") fall back to HTTP when serving, else no address.
const R = [];
const t = (name, fn) => { try { fn(); R.push("PASS " + name); } catch (e) { R.push("FAIL " + name + ": " + e.message); } };
const eq = (a, b, m) => { if (JSON.stringify(a) !== JSON.stringify(b)) throw new Error(m + ": got " + JSON.stringify(a) + " want " + JSON.stringify(b)); };
const now = Math.floor(Date.now() / 1000);
const C = (id, labels, name = id) => ({ Id: id, Names: [`/${name}`], Image: "nginx", State: "running", Status: "Up 1 hour", Created: now - 60,
  Ports: [{ IP: "0.0.0.0", PrivatePort: 80, PublicPort: 8080, Type: "tcp" }], Labels: labels });
const HOSTILE = {
  query: "outside.example?x",
  hash: "outside.example/#",
  at: "x@outside.example",
  backslash: "outside.example\\x",
  markup: '"><img src=x onerror="window.pwned=1">',
  space: "a b",
  dot: "web.",
  idn: "bücher",
};
ui.vm = "running";
kiri.on({ type: "status", version: "0.1.4", dev: true, share: true, app: "Kiri", ours: "kiri", context: "kiri" });
kiri.on({ type: "lists", containers: [
  C("good", { "dev.kiri.domain": "api.myapp" }),
  C("upper", { "dev.kiri.domain": "Api.Shop.kiri.localhost" }),
  C("proj-only", { "com.docker.compose.project": "my-project" }, "supabase_kong_my-project"),
  C("proj-dot", { "com.docker.compose.project": "my-project" }, "Lo.Dot"),
  ...Object.entries(HOSTILE).map(([k, v]) => C("h-" + k, { "dev.kiri.domain": v })),
], images: [], volumes: [], networks: [] });
const click = (el) => el.dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true }));
const row = (k) => document.querySelector(`#content tr[data-key="${k}"]`);
const opens = (el) => [...el.querySelectorAll("[data-open]")].map((b) => b.dataset.open);

t("a plain label, a Compose name and a typed suffix make an address", () => {
  eq(localUrl(C("a", { "dev.kiri.domain": "api.myapp" }), "a"), "http://api.myapp.kiri.localhost", "label");
  eq(localUrl(C("a", { "dev.kiri.domain": "Api.Shop.kiri.localhost, other" }), "a"), "http://api.shop.kiri.localhost", "typed suffix, upper case");
  eq(localUrl(C("a", { "com.docker.compose.project": "shop", "com.docker.compose.service": "web" }), "a"), "http://web.shop.kiri.localhost", "compose");
  eq(localUrl(C("a", {}), "My_App"), "http://my_app.kiri.localhost", "container name");
  eq(localUrl(C("a", { "com.docker.compose.project": "shop" }), "My_App"), "http://my_app.kiri.localhost", "project only");
  eq(localUrl(C("a", { "dev.kiri.domain": "chosen", "com.docker.compose.project": "shop", "com.docker.compose.service": "web" }), "a"), "http://chosen.kiri.localhost", "explicit precedence");
});
t("an empty Compose service label falls back to the container name", () => {
  eq(localUrl(C("a", { "com.docker.compose.project": "shop", "com.docker.compose.service": "" }), "My_App"), "http://my_app.kiri.localhost", "empty service");
});
t("a hostile label makes no address", () => {
  for (const [k, v] of Object.entries(HOSTILE)) eq(localUrl(C("a", { "dev.kiri.domain": v }), "a"), "", k);
  eq(localUrl(C("a", { "com.docker.compose.project": "shop", "com.docker.compose.service": "w/#x" }), "a"), "", "compose service");
  eq(localUrl(C("a", {}), "a b"), "", "container name");
  eq(localUrl(C("a", { "com.docker.compose.project": "shop" }), "a b"), "", "project-only invalid container name");
});
t("the list shows the good addresses only", () => {
  eq(opens(row("good")).some((u) => new URL(u).host === "api.myapp.kiri.localhost"), true, "good row");
  eq(opens(row("upper")).some((u) => new URL(u).host === "api.shop.kiri.localhost"), true, "upper row");
  for (const k of Object.keys(HOSTILE).map((k) => "h-" + k)) {
    const r = row(k);
    if (!r) throw new Error(`no row for ${k}`);
    eq(opens(r).filter((u) => new URL(u).hostname !== "localhost"), [], `${k}: an address`);
    eq(r.querySelector(".sub-addr, .kbadge"), null, `${k}: address under the name or badge`);
  }
});
t("a hostile label's ⋯ menu has no Open", () => {
  click(row("h-query").querySelector("[data-more]"));
  const items = [...document.querySelectorAll(".menu button")].map((b) => b.textContent);
  eq([...document.querySelectorAll(".menu [data-open]")].map((b) => b.dataset.open), [], "Open in menu: " + items.join(" | "));
  document.body.click();
});
t("a hostile label's page has no chip and no Open", () => {
  click(row("h-markup").querySelector("[data-detail]"));
  eq(document.querySelector("#content .dhead .local"), null, "chip");
  eq(document.querySelector('#content .dacts [data-open]'), null, "Open button");
});
t("the markup label never ran", () => {
  eq(window.pwned, undefined, "onerror ran");
  eq(document.querySelector('img[src="x"]'), null, "an injected img");
});
kiri.on({ type: "composeprojects", logos: {}, projects: [{ name: "my-project", dir: "", files: [], readable: false, services: [], containers: [
  { service: "", id: "proj-only", name: "supabase_kong_my-project", image: "nginx", state: "running", status: "Up 1 hour" },
  { service: "", id: "proj-dot", name: "Lo.Dot", image: "nginx", state: "running", status: "Up 1 hour" },
] }] });
show("compose");
t("Compose view renders a project-only row with the container name", () => {
  const r = row("proj-only");
  if (!r) throw new Error("no Compose row for proj-only");
  eq(r.matches(".member"), true, "member row");
  eq(opens(r), ["http://supabase_kong_my-project.kiri.localhost", "http://localhost:8080"], "proj-only open url");
  eq(r.querySelector(".sub-addr")?.textContent, "supabase_kong_my-project.kiri.localhost", "proj-only sub-addr");
  eq(r.textContent.includes("undefined."), false, "no undefined.<project>");
  click(r.querySelector("[data-more]"));
  const menuOpens = [...document.querySelectorAll(".menu [data-open]")].map((b) => b.dataset.open);
  eq(menuOpens, ["http://supabase_kong_my-project.kiri.localhost"], "proj-only menu Open");
  document.body.click();
  eq(opens(row("proj-dot")), ["http://lo.dot.kiri.localhost", "http://localhost:8080"], "proj-dot open url");
});
t("with HTTPS on, TLS-refused names use HTTP when serving and dotted names use HTTPS", () => {
  const rp = (http, https) => ({ type: "routerports",
    http: { port: 80, default: 80, running: true, serving: true, env: null, ...http },
    https: { port: 443, default: 443, running: true, serving: true, env: null, ...https } });
  const was = { https: ui.https, rports: ui.rports, suffix: ui.suffix };
  try {
    ui.https = true;
    ui.suffix = "kiri.local";
    kiri.on(rp({}, {}));
    const supa = C("s", { "com.docker.compose.project": "my-project" }, "supabase_kong_my-project");
    const dot = C("d", { "com.docker.compose.project": "my-project" }, "Lo.Dot");
    eq(localUrl(supa, "supabase_kong_my-project"), "http://supabase_kong_my-project.kiri.local", "underscore falls back to http");
    eq(localUrl(C("a", {}), "My_App"), "http://my_app.kiri.local", "plain underscore falls back to http");
    eq(localUrl(C("a", {}), "a.-b"), "http://a.-b.kiri.local", "label leading dash falls back to http");
    eq(localUrl(C("a", {}), "a-.b"), "http://a-.b.kiri.local", "label trailing dash falls back to http");
    eq(localUrl(dot, "Lo.Dot"), "https://lo.dot.kiri.local", "dotted project-only uses https");
    eq(localUrl(C("a", { "com.docker.compose.project": "shop", "com.docker.compose.service": "web" }), "a"), "https://web.shop.kiri.local", "dotted compose uses https");
    eq(localUrl(C("a", { "dev.kiri.domain": "api.myapp" }), "a"), "https://api.myapp.kiri.local", "dotted label uses https");
    eq(opens(row("proj-only")), ["http://supabase_kong_my-project.kiri.local", "http://localhost:8080"], "Compose row underscore stays http");
    eq(opens(row("proj-dot")), ["https://lo.dot.kiri.local", "http://localhost:8080"], "Compose row dotted uses https");
    kiri.on(rp({ port: 8080 }, { port: 8443 }));
    eq(localUrl(supa, "supabase_kong_my-project"), "http://supabase_kong_my-project.kiri.local:8080", "http fallback keeps http port");
    eq(localUrl(dot, "Lo.Dot"), "https://lo.dot.kiri.local:8443", "https keeps https port");
    for (const st of [{ running: false, serving: false }, { running: true, serving: false }]) {
      kiri.on(rp(st, {}));
      eq(localUrl(supa, "supabase_kong_my-project"), "", "no address when http router down/paused");
      eq(localUrl(C("a", {}), "a.-b"), "", "no address for label-edge dash when http down/paused");
      eq(localUrl(dot, "Lo.Dot"), "https://lo.dot.kiri.local", "dotted https still works when http paused");
    }
    kiri.on(rp({}, { running: true, serving: false }));
    eq(localUrl(dot, "Lo.Dot"), "", "no address for https name when https paused");
    eq(localUrl(supa, "supabase_kong_my-project"), "http://supabase_kong_my-project.kiri.local", "http fallback still works when https paused");
  } finally {
    ui.https = was.https;
    ui.rports = was.rports;
    ui.suffix = was.suffix;
    render();
  }
});
report(R);
