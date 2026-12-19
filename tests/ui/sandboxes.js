// Sandboxes (#1186): a list like the others (provider tabs, search, sort,
// Delete), New sandbox in the header, a sandbox's page with Overview,
// Terminal and Files as a container's, each sandbox keeping its own terminal,
// and the providers' keys in Settings → Sandboxes, never sent back.
const R = [];
const t = (name, fn) => { try { fn(); R.push("PASS " + name); } catch (e) { R.push("FAIL " + name + ": " + e.message); } };
const eq = (a, b, m) => { if (JSON.stringify(a) !== JSON.stringify(b)) throw new Error(m + ": got " + JSON.stringify(a) + " want " + JSON.stringify(b)); };
const rows = () => [...document.querySelectorAll("#content tbody tr.row")].map((r) => r.dataset.key);
const sentOf = (type) => sent.filter((m) => m.type === type).map((m) => m.value);
const now = Date.now() / 1000;
const providers = [
  { id: "docker", name: "Docker", ready: true, fields: [] },
  { id: "e2b", name: "E2B", ready: true, fields: [{ name: "key", label: "API key", secret: true, set: true }] },
  { id: "vercel", name: "Vercel Sandbox", ready: false, fields: [{ name: "key", label: "API key", secret: true, set: false }, { name: "team", label: "Team ID", secret: false, set: true, value: "team_1" }, { name: "project", label: "Project ID", secret: false, set: false, value: "" }] },
];
const list = (ids) => ({ type: "sandboxes", providers, sandboxes: ids.map(([id, provider, image]) => ({ id, provider, image, created: now - 60 })) });
const term = () => document.querySelector("#dbody > .term");
const lastBlock = () => [...term().querySelectorAll(".console > div")].pop();

try {
t("Sandboxes is in Kiri's own section of the sidebar", () => {
  const b = document.querySelector('nav [data-view="sandboxes"]');
  eq([!!b, b?.closest("nav").querySelector('[data-view="usb"]') !== null], [true, true], "nav");
});
sent.length = 0;
show("sandboxes");
t("opening it asks for the sandboxes", () => eq(sent.some((m) => m.type === "sandboxes"), true, "sent"));
kiri.on(list([]));
t("none yet: the empty page says what a sandbox is", () => eq(/No sandboxes yet/.test($("content").textContent) && /fresh machine/.test($("content").textContent), true, "empty"));
t("New sandbox is in the header, as Pull image is on Images", () => eq($("hright").querySelector("[data-sbxnew]")?.textContent, "New sandbox", "button"));

kiri.on(list([["sbx_a1", "docker", null], ["sbx_b2", "e2b", "python:3.13"], ["sbx_c3", "e2b", null]]));
t("one row per sandbox, through the shared list", () => eq([rows(), !!document.querySelector('#content table[data-view="sandboxes"]')], [["sbx_a1", "sbx_b2", "sbx_c3"], true], "rows"));
t("the sidebar counts them", () => eq($("n-sandboxes").textContent, "3", "count"));
t("Kiri asks each one's provider for its state", () => eq(sentOf("sandboxstate").map((v) => v.id), ["sbx_a1", "sbx_b2", "sbx_c3"], "asked"));
kiri.on({ type: "sandboxstate", id: "sbx_a1", state: "running" });
kiri.on({ type: "sandboxstate", id: "sbx_c3", state: "gone" });
t("the Status column says running, or stopped for one whose time ran out", () => eq([...document.querySelectorAll("#content tbody tr.row .col-state")].map((c) => c.textContent.trim()), ["Running", "—", "Stopped"], "status"));
t("a tab for each provider that has one", () => eq([...$("ltabs").querySelectorAll("[data-ltab]")].map((b) => b.dataset.ltab), ["all", "docker", "e2b"], "tabs"));
$("ltabs").querySelector('[data-ltab="e2b"]').click();
t("a provider's tab shows only its sandboxes", () => eq(rows(), ["sbx_b2", "sbx_c3"], "e2b"));
$("ltabs").querySelector('[data-ltab="all"]').click();
ui.filter = "python"; render();
t("search finds a sandbox by its image", () => eq(rows(), ["sbx_b2"], "search"));
ui.filter = ""; render();
t("the search box names what it searches", () => eq($("gq").placeholder, "Search sandboxes…", "placeholder"));

document.querySelector("[data-sbxnew]").click();
t("New sandbox asks which provider, of the ready ones, and an image", () => {
  const opts = [...document.querySelectorAll("#sbx-provider option")].map((o) => o.value);
  eq([opts, !!$("sbx-image"), document.activeElement === $("sbx-image")], [["docker", "e2b"], true, true], "dialog");
});
sent.length = 0;
$("sbx-provider").value = "e2b"; $("sbx-image").value = "node:22";
document.querySelector(".scrim form").requestSubmit();
t("Create sends the provider and image, and the button says it's creating", () => {
  eq(sentOf("sandboxcreate"), [{ provider: "e2b", image: "node:22" }], "sent");
  eq([!!document.querySelector(".scrim"), $("hright").querySelector("[data-sbxnew]").disabled, $("hright").textContent.trim()], [false, true, "Creating…"], "busy");
});
sent.length = 0;
kiri.on({ type: "sandboxop", op: "create", id: "sbx_d4" });
kiri.on(list([["sbx_a1", "docker", null], ["sbx_b2", "e2b", "python:3.13"], ["sbx_c3", "e2b", null], ["sbx_d4", "e2b", "node:22"]]));
t("the new sandbox opens on its Terminal, and Kiri asks for its prompt", () => {
  eq([sbx.detail?.id, sbx.detail?.tab, !!term()], ["sbx_d4", "terminal", true], "page");
  eq(sentOf("sandboxexec").length, 1, "probe");
});
t("its page: a crumb back to Sandboxes, its provider, and the tabs", () => {
  eq($("title").textContent.replace(/\s+/g, ""), "Sandboxes›sbx_d4", "crumb");
  eq(/Sandbox on E2B/.test(document.querySelector(".dhead").textContent), true, "who");
  eq([...document.querySelectorAll("[data-sbxtab]")].map((b) => b.textContent), ["Overview", "Terminal", "Files"], "tabs");
});
const probe = sentOf("sandboxexec")[0];
kiri.on({ type: "sandboxexec", id: "sbx_d4", cmd: probe.cmd, code: 0, stdout: "\n\x1euser\x1fbox\x1f/home/user", stderr: "" });
t("the prompt is the sandbox's own user, host and folder", () => eq(term().querySelector("form span").textContent, "user@box:/home/user$ ", "ps1"));

sent.length = 0;
const run = (cmd) => { const i = term().querySelector("input"); i.value = cmd; term().querySelector("form").requestSubmit(); return sentOf("sandboxexec").pop(); };
const ran = run("ls /nope");
t("a command runs with sh in the folder the last one ended in", () => eq([ran.id, /^cd -- '\/home\/user'/.test(ran.cmd), /ls \/nope/.test(ran.cmd)], ["sbx_d4", true, true], "cmd"));
t("it says it's running until it answers", () => eq(lastBlock().querySelector(".body").textContent, "running…", "pending"));
kiri.on({ type: "sandboxexec", id: "sbx_d4", cmd: ran.cmd, code: 2, stdout: "\n\x1euser\x1fbox\x1f/home/user", stderr: "ls: /nope: No such file or directory\n" });
t("its errors under the command, not in the prompt, and the exit code when not 0", () => {
  eq([lastBlock().querySelector(".body").textContent, lastBlock().querySelector(".exit")?.textContent], ["ls: /nope: No such file or directory", "exit 2"], "done");
  eq(term().querySelector("form span").textContent, "user@box:/home/user$ ", "prompt");
});

document.querySelector('[data-sbxback]').click();
t("the crumb goes back to the list", () => eq([sbx.detail, rows().length], [null, 4], "back"));
document.querySelector('#content tr[data-key="sbx_a1"] td:nth-child(3)').click();
t("a click on a row opens its sandbox", () => eq(sbx.detail?.id, "sbx_a1", "open"));
document.querySelector('[data-sbxtab="terminal"]').click();
t("switching to another sandbox's Terminal starts it empty", () => eq(term().querySelectorAll(".console > div").length, 0, "fresh"));
document.querySelector('[data-sbxback]').click();
document.querySelector('#content tr[data-key="sbx_d4"] td:nth-child(3)').click();
document.querySelector('[data-sbxtab="terminal"]').click();
t("and switching back keeps the first one's commands", () => eq(/No such file/.test(term().textContent), true, "kept"));
const t1 = term().querySelector("input");
t1.value = ""; t1.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowUp", bubbles: true }));
t("↑ brings back its last command", () => eq(t1.value, "ls /nope", "history"));

sent.length = 0;
document.querySelector('[data-sbxtab="files"]').click();
t("Files asks for the root folder", () => eq(sentOf("sandboxfiles"), [{ id: "sbx_d4", path: "/" }], "ls"));
kiri.on({ type: "sandboxfiles", id: "sbx_d4", path: "/", entries: [{ name: "etc", dir: true, size: 0, mtime: now }, { name: "notes.txt", dir: false, size: 12, mtime: now }, { name: "big.bin", dir: false, size: 9e6, mtime: now }] });
t("folders and files, as in a container's Files", () => eq([...document.querySelectorAll("#dbody table.files .fname span")].map((s) => s.textContent), ["etc", "notes.txt", "big.bin"], "entries"));
sent.length = 0;
document.querySelector('[data-sbxfile="/notes.txt"]').click();
t("a file's row asks for its text", () => eq(sentOf("sandboxpreview"), [{ id: "sbx_d4", path: "/notes.txt" }], "preview"));
kiri.on({ type: "sandboxpreview", id: "sbx_d4", path: "/notes.txt", text: "hello world\n" });
t("and shows it beside the list", () => eq(document.querySelector(".preview-pane .console").textContent, "hello world\n", "text"));
sent.length = 0;
document.querySelector('[data-sbxfile="/big.bin"]').click();
t("a file too large to show isn't fetched", () => eq([sentOf("sandboxpreview").length, /larger than 256 KB/.test(document.querySelector(".preview-pane").textContent)], [0, true], "big"));
document.querySelector("[data-sbxsave]").click();
t("Save to Downloads asks for it", () => eq(sentOf("sandboxsave"), [{ id: "sbx_d4", path: "/big.bin" }], "save"));
document.querySelector('[data-sbxdir="/etc"]').click();
t("a folder's row opens it", () => eq(sentOf("sandboxfiles").pop(), { id: "sbx_d4", path: "/etc" }, "cd"));

kiri.on({ type: "sandboxstate", id: "sbx_d4", state: "stopped" });
document.querySelector('[data-sbxtab="terminal"]').click();
t("an ended sandbox says Stopped, keeps its commands, and takes no more", () => {
  eq([document.querySelector(".dhead .pill")?.textContent, /No such file/.test(term().textContent), term().querySelector("form").hidden], ["Stopped", true, true], "ended");
});
sent.length = 0;
document.querySelector(".dacts [data-sbxdel]").click();
t("Delete asks first", () => eq(/Delete sbx_d4\?/.test(document.querySelector(".scrim")?.textContent || ""), true, "ask"));
document.querySelector(".scrim .btn.danger").click();
t("then deletes it and goes back to the list without it", () => eq([sentOf("sandboxdestroy"), sbx.detail, rows().includes("sbx_d4")], [[{ id: "sbx_d4" }], null, false], "gone"));

kiri.on({ type: "state", state: "stopped" });
show("sandboxes");
kiri.on(list([["sbx_b2", "e2b", "python:3.13"]]));
t("with the engine stopped, a hosted provider's sandboxes still list", () => eq(rows(), ["sbx_b2"], "stopped"));
kiri.on({ type: "state", state: "running" });

prefs.tab = "sandboxes"; show("settings");
t("Settings has a Sandboxes tab with each provider", () => {
  eq(!!document.querySelector('[data-stab="sandboxes"]'), true, "tab");
  eq([...document.querySelectorAll(".settings-body .pref .t")].map((x) => x.textContent.trim()), ["Docker", "E2B", "Vercel Sandbox"], "providers");
});
t("Docker needs nothing; the others say ready or not, and offer Edit or Set up", () => {
  eq([...document.querySelectorAll(".settings-body .pref")].map((p) => p.querySelector("[data-sbxedit]")?.textContent || ""), ["", "Edit", "Set up"], "buttons");
});
document.querySelector('[data-sbxedit="vercel"]').click();
t("a provider's form: its key as a password, its other fields as they are", () => {
  const f = [...document.querySelectorAll('[data-sbxform="vercel"] input')].map((i) => [i.dataset.sbxf, i.type, i.value]);
  eq(f, [["key", "password", ""], ["team", "text", "team_1"], ["project", "text", ""]], "fields");
});
sent.length = 0;
document.querySelector('[data-sbxform="vercel"] [data-sbxf="project"]').value = "prj_9";
document.querySelector('[data-sbxkeep="vercel"]').click();
t("Save leaves an untyped key alone and sends the rest", () => eq(sentOf("sandboxprovider"), [{ id: "vercel", fields: { team: "team_1", project: "prj_9" } }], "save"));
kiri.on({ type: "sandboxop", op: "provider", id: "vercel" });
t("saved, the form closes", () => eq(document.querySelector("[data-sbxform]"), null, "closed"));
document.querySelector('[data-sbxedit="e2b"]').click();
t("a saved key is never shown: its field says it's saved", () => {
  const k = document.querySelector('[data-sbxform="e2b"] [data-sbxf="key"]');
  eq([k.type, k.value, k.placeholder], ["password", "", "Saved: type to replace"], "key");
});
} catch (e) { R.push("FAIL stopped: " + e.message); }
report(R);
