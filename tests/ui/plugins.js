// End-to-end UI test for Kiri plugin places (A-N, settings, install prompt, manager).
(async () => {
const tick = () => new Promise((r) => setTimeout(r, 0));
ui.vm = "running";
ui.containers.push({
  Id: "c-kafka-1",
  Names: ["/shop-kafka"],
  Image: "bitnami/kafka:3.8",
  State: "running",
  Ports: [{ PublicPort: 9092, PrivatePort: 9092, Type: "tcp" }],
  Labels: { "app": "kafka" },
  KiriStartedAt: Date.now() / 1000 - 120,
});
ui.images.push({ Id: "sha256:aaa111", RepoTags: ["bitnami/kafka:3.8"], Size: 120000000, Created: Date.now() / 1000 - 3600 });

const plSent = [];
const post0 = window.webkit.messageHandlers.kiri.postMessage;
window.webkit.messageHandlers.kiri.postMessage = (m) => {
  post0(m);
  const o = JSON.parse(m);
  plSent.push(o);
  if (o.cmd === "plugin" && o.action === "job") {
    const { req, kind, page, tab, action, values } = o.value || {};
    if (kind === "page") {
      kiri.on({
        type: "plugin-result",
        req,
        ok: true,
        result: {
          subtitle: `Page ${page}`,
          blocks: [
            { h: "Kafka Topics", sub: "3 active" },
            { tiles: [{ k: "Topics", v: "3", tone: "good" }, { k: "Lag", v: "12", tone: "warning" }] },
            { table: { cols: ["Topic", "Lag"], right: [1], rows: [{ cells: [{ text: "orders" }, { badge: "12", tone: "warning" }] }] } },
            { form: { id: "create-topic", submit: "Create", fields: [{ key: "name", label: "Topic name", type: "text", value: "events" }] } },
          ],
        },
      });
    } else if (kind === "tab") {
      kiri.on({ type: "plugin-result", req, ok: true, result: { blocks: [{ h: "Topics Tab" }, { text: `Tab ${tab} loaded` }] } });
    } else if (kind === "fact") {
      kiri.on({ type: "plugin-result", req, ok: true, result: { text: "12 lagging", tone: "warning" } });
    } else if (kind === "column") {
      kiri.on({ type: "plugin-result", req, ok: true, result: { cells: { "c-kafka-1": { text: "12 lag", tone: "warning" } } } });
    } else if (kind === "action") {
      kiri.on({ type: "plugin-result", req, ok: true, result: { toast: { text: `Action ${action}: ${values?.name || "ok"}`, tone: "good" } } });
    }
    return;
  }
  if (o.cmd === "plugin" && o.action === "activity" && !window.plActQuiet) {
    kiri.on({ type: "plugin-activity", lines: [{ at: Date.now(), id: "kafka-ui", kind: "page", ok: true, ms: 4, text: "ok" }] });
  }
};

const pluginFixture = {
  id: "kafka-ui",
  name: "Kafka UI",
  publisher: "acme",
  version: "0.1.0",
  description: "Topics and consumer lag.",
  runs: "wasm",
  on: true,
  state: "ready",
  error: "",
  mark: { letters: "KU", colour: "#231F20", svg: "" },
  perms: ["Show a note in the status bar", "Add its own section to the sidebar", "No internet"],
  sites: [],
  status: { text: "12 lagging", tone: "warning", lines: [{ text: "orders: 12 behind", tone: "warning" }], buttons: [{ label: "Open topics", go: "page:topics" }] },
  places: {
    status: true,
    notices: true,
    actions: [{ id: "lag", on: "container", label: "Show lag", when: { image: "*kafka*" } }],
    tabs: [{ id: "topics", on: "container", label: "Topics", when: { image: "*kafka*" } }],
    facts: [{ id: "lag", on: "container", label: "Lag", when: { image: "*kafka*" } }],
    columns: [{ id: "lag", on: "containers", label: "Lag" }],
    page: null,
    section: { name: "Kafka", settings: true, pages: [{ id: "topics", label: "Topics", icon: "list", count: 3 }, { id: "groups", label: "Groups", icon: "users", count: 2 }] },
    share: [],
    deploy: [],
    scan: [],
    checks: [],
    commands: [],
  },
  settings: [
    { key: "broker", label: "Broker", help: "Host:port", type: "text", value: "kafka:9092", choices: [] },
    { key: "token", label: "API Token", help: "Secret", type: "secret", value: "", set: true, choices: [] },
  ],
};

kiri.on({ type: "plugins", plugins: [pluginFixture] });
show("containers");
await tick();

const fails = [];
const check = (cond, msg) => { if (!cond) fails.push("FAIL " + msg); };

// A: status bar note + popover panel
const note = document.querySelector('#statusbar [data-plnote="kafka-ui"]');
check(!!note && note.textContent.includes("12 lagging"), "status bar note missing");
note?.click();
check(!!document.querySelector(".plpanel"), "status note popover did not open");

// H: custom column in containers table
check(!!document.querySelector('th.plcol[data-plcolp="kafka-ui"]'), "containers custom column header missing");
check([...document.querySelectorAll("td.plcol")].some((td) => td.textContent.includes("12 lag")), "containers custom column cell missing");

// B: container context menu action
const moreBtn = document.querySelector('[data-more="c-kafka-1"]');
if (moreBtn) {
  openMenu(moreBtn, "c-kafka-1");
  const actBtn = document.querySelector('.menu [data-plact="kafka-ui|lag"]');
  check(!!actBtn, "plugin menu item missing on kafka container");
  actBtn?.click();
  await tick();
  check(plSent.some((s) => s.cmd === "plugin" && s.action === "job" && s.value?.kind === "action" && s.value?.action === "lag"), "action job not sent");
}

// C: container detail tab & fact
openDetail("c-kafka-1");
render();
await tick();
check(!!document.querySelector('.dfacts .plfact'), "container detail plugin fact missing");
const tabBtn = document.querySelector('.dtabs [data-pltab="kafka-ui|topics"]');
check(!!tabBtn, "container detail plugin tab missing");
tabBtn?.click();
await tick();
check(document.querySelector("#pl-tabbody")?.textContent.includes("Tab topics loaded"), "container detail plugin tab body missing");

// E: sidebar has no PLUGINS section and no plugin rows until explicitly pinned
check(![...document.querySelectorAll("aside .navlabel")].some((el) => el.textContent.trim().toLowerCase().startsWith("plugins")), "PLUGINS sidebar section header should not exist");
check(!document.querySelector('aside [data-plview="kafka-ui:topics"]'), "plugin should not appear in sidebar before pinning");
show("settings");
document.querySelector('[data-plset="__manager__"]')?.click();
document.querySelector('[data-plopen="kafka-ui"]')?.click();
const submitSettings = () => document.querySelector('form[data-plsettings="kafka-ui"]')?.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
const saveBar = () => document.querySelector(".settings-body .plx-savebar");
// The plugin page: a header, tabs, and Overview first for a plugin that is set up.
check(document.querySelector(".plx-dhead h3")?.textContent.includes("Kafka UI"), "plugin page header missing");
check([...document.querySelectorAll(".plx-tabs button")].map((b) => b.textContent.trim().replace(/\d+$/, "")).join("|") === "Overview|Settings|Permissions|Activity", "plugin page tabs wrong");
check(document.querySelector(".plx-tabs button.on")?.dataset.plxtab === "overview", "a set-up plugin should open on Overview");
check(document.querySelector(".plx-adds")?.textContent.includes("Show lag"), "Overview should list what the plugin adds");
check(document.querySelector(".plx-pill")?.textContent.includes("Running"), "plugin page should say it is running");
// In Kiri: a place switch takes effect at once, with no Save strip.
document.querySelector('[data-plxtab="settings"]')?.click();
document.querySelector('[data-plxplace="pin"]')?.click();
check(!saveBar() && !document.querySelector("[data-plxdiscard]"), "there is no Save strip: settings save as they change");
check(!!document.querySelector('aside [data-plview="kafka-ui:topics"]'), "a place switch takes effect at once");
check([...document.querySelectorAll("#toasts .toast")].some((t) => t.textContent.includes("Saved")), "a saved change says Saved");
check(!plSent.some((s) => s.cmd === "plugin" && s.action === "set"), "saving only a place must not send settings to the plugin");
const secPageBtn = document.querySelector('aside [data-plview="kafka-ui:topics"]');
check(!!secPageBtn, "pinned plugin did not appear in Kiri sidebar nav");
secPageBtn?.click();
await tick();
check(document.querySelector("#content .plbody h3.plh")?.textContent.includes("Kafka Topics"), "plugin page heading missing");
check(document.querySelectorAll("#content .pltiles .scard").length === 2, "plugin page tiles missing");
const form = document.querySelector('form[data-plform="create-topic"]');
check(!!form, "plugin page form missing");
form?.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
await tick();
check(plSent.some((s) => s.cmd === "plugin" && s.action === "job" && s.value?.action === "create-topic" && s.value?.values?.name === "events"), "form submit action job not sent");

// G: plugin settings pane + secret Keychain badge + save
show("settings");
const setTab = document.querySelector('[data-plset="__manager__"]');
check(!!setTab, "Plugins settings tab missing");
setTab?.click();
document.querySelector('[data-plopen="kafka-ui"]')?.click();
document.querySelector('[data-plxtab="settings"]')?.click();
check(document.querySelector(".settings-body .plx-secret")?.textContent.includes("Saved"), "a saved secret should say it is saved");
check(!document.querySelector('.settings-body input[type="password"]'), "a saved secret must show as dots until Replace is clicked");
check(!saveBar()?.classList.contains("show"), "nothing changed, so no save bar");
const typeIn = (key, v) => { const el = document.querySelector(`form[data-plsettings] [data-plfield="${key}"]`); el.value = v; el.dispatchEvent(new Event("input", { bubbles: true })); };
// A saved value is text with Edit beside it: changing it is a deliberate step.
const brokerVal = () => document.querySelector(".settings-body .plx-val")?.textContent;
check(!document.querySelector('[data-plfield="broker"]') && brokerVal() === "kafka:9092" && !!document.querySelector('[data-plxedit="broker"]'), "a saved setting shows as text with Edit, not an open field");
document.querySelector('[data-plxedit="broker"]')?.click();
check(document.activeElement?.dataset?.plfield === "broker" && document.activeElement.value === "kafka:9092", "Edit opens the field on the saved value, with the cursor in it");
typeIn("broker", "kafka:9000");
document.querySelector('[data-plxeditx="broker"]')?.click();
check(!document.querySelector('[data-plfield="broker"]') && brokerVal() === "kafka:9092" && !saveBar()?.classList.contains("show"), "Cancel puts the saved value back and leaves nothing to save");
document.querySelector('[data-plxedit="broker"]')?.click();
typeIn("broker", "kafka:9093");
check(document.querySelector('[data-plfield="broker"]')?.parentElement.querySelector('button[type="submit"]')?.disabled === false, "typing should switch on the Save beside the field");
render();
check(document.querySelector('[data-plfield="broker"]')?.value === "kafka:9093", "a redraw must keep what was typed");
submitSettings();
await tick();
const sets = plSent.filter((s) => s.cmd === "plugin" && s.action === "set" && s.id === "kafka-ui");
check(sets.length === 1 && JSON.stringify(sets[0].value) === JSON.stringify({ broker: "kafka:9093" }), "Save should send only what changed: " + JSON.stringify(sets.map((s) => s.value)));
check(document.querySelector(".settings-body .plx-saving")?.textContent.includes("Saving") && document.querySelector('[data-plfield="broker"]')?.parentElement.querySelector('button[type="submit"]')?.disabled === true, "the field should say it is saving");
// The plugin turns a value down: the reason shows by the field and nothing is lost.
kiri.on({ type: "plugin-settings-error", id: "kafka-ui", errors: { broker: "No broker answers there" } });
check(document.querySelector(".settings-body .plerr")?.textContent.includes("No broker answers there"), "the plugin's reason should show by the field");
check([...document.querySelectorAll("#toasts .toast.error")].some((t) => t.textContent.includes("No broker answers there")), "a notice should say the setting was turned down");
check(document.querySelector('[data-plfield="broker"]')?.value === "kafka:9093", "a refused value stays in the field");
// Saved: the draft goes, and the bar with it.
submitSettings();
kiri.on({ type: "plugins", plugins: [{ ...pluginFixture, settings: [{ ...pluginFixture.settings[0], value: "kafka:9093" }, pluginFixture.settings[1]] }] });
kiri.on({ type: "plugin-settings-saved", id: "kafka-ui" });
check(!saveBar()?.classList.contains("show"), "after a save the bar goes");
check(!document.querySelector('[data-plfield="broker"]') && brokerVal() === "kafka:9093", "the saved value shows, closed again");
// A number setting is kept as typed, and has to be a number to be saved.
const saved93 = { ...pluginFixture, settings: [{ ...pluginFixture.settings[0], value: "kafka:9093" }, pluginFixture.settings[1]] };
const retries = (v) => ({ key: "retries", label: "Retries", help: "", type: "number", value: v, choices: [] });
kiri.on({ type: "plugins", plugins: [{ ...saved93, settings: [...saved93.settings, retries(3)] }] });
const setsNow = () => plSent.filter((s) => s.cmd === "plugin" && s.action === "set" && s.id === "kafka-ui");
document.querySelector('[data-plxedit="retries"]')?.click();
typeIn("retries", "-");
check(document.querySelector('[data-plfield="retries"]')?.value === "-", "a half-typed number is left as typed");
typeIn("retries", "");
const setsBefore = setsNow().length;
submitSettings();
check(setsNow().length === setsBefore && document.querySelector(".settings-body .plerr")?.textContent.includes("Enter a number"), "an empty number field is turned down, and nothing is sent");
typeIn("retries", "3");
check(!saveBar()?.classList.contains("show") && !!document.querySelector('[data-plfield="retries"]'), "typing the saved value back leaves nothing to save, and the field stays open until Cancel");
document.querySelector('[data-plxeditx="retries"]')?.click();
check(!document.querySelector('[data-plfield="retries"]'), "Cancel closes it");
document.querySelector('[data-plxedit="retries"]')?.click();
typeIn("retries", "5");
submitSettings();
check(setsNow().pop()?.value?.retries === 5, "a number is sent as a number: " + JSON.stringify(setsNow().pop()?.value));
kiri.on({ type: "plugins", plugins: [{ ...saved93, settings: [...saved93.settings, retries(5)] }] });
kiri.on({ type: "plugin-settings-saved", id: "kafka-ui" });
check(!document.querySelector('[data-plfield="retries"]') && !saveBar()?.classList.contains("show"), "a saved number closes again");
// A typed secret does not outlive the Settings screen it was typed on.
document.querySelector('[data-plxreplace="token"]')?.click();
typeIn("token", "typed-then-left");
document.querySelector('.settings-tabs [data-stab], [data-stab]')?.click();
check(!("token" in (KIRI_PLUGINS.state.draft["kafka-ui"] || {})) && KIRI_PLUGINS.state.replacing === "", "going to another Settings tab drops a typed secret");
kiri.on({ type: "plugins", plugins: [saved93] });
document.querySelector('[data-plset="__manager__"]')?.click();
document.querySelector('[data-plopen="kafka-ui"]')?.click();
document.querySelector('[data-plxtab="settings"]')?.click();
check(!document.querySelector('.settings-body input[type="password"]'), "back on Settings, the secret is dots again");
// Replace a secret, then Cancel: nothing is sent.
document.querySelector('[data-plxreplace="token"]')?.click();
typeIn("token", "s3cret");
check(document.querySelector('.settings-body input[type="password"]')?.parentElement.querySelector('button[type="submit"]')?.disabled === false, "a typed secret has a Save beside it");
const nSets = plSent.filter((s) => s.action === "set").length;
document.querySelector('[data-plxreplace=""]')?.click();
check(!document.querySelector('.settings-body input[type="password"]'), "Cancel should put the dots back");
check(plSent.filter((s) => s.action === "set").length === nSets, "Cancel must send nothing");
// A typed secret is never in the page's markup, and doesn't outlive leaving the tab.
document.querySelector('[data-plxreplace="token"]')?.click();
typeIn("token", "s3cret-typed");
check(document.querySelector('form[data-plsettings] [data-plfield="token"]')?.value === "s3cret-typed", "the typed secret stays in its field across a redraw");
check(!document.querySelector(".settings-body").innerHTML.includes("s3cret-typed"), "a typed secret must not be written into the markup");
document.querySelector('[data-plxtab="permissions"]')?.click();
check(!KIRI_PLUGINS.state.draft["kafka-ui"]?.token, "a typed secret must be dropped when its tab is left");
document.querySelector('[data-plxtab="settings"]')?.click();
check(!document.querySelector('.settings-body input[type="password"]'), "back on Settings the secret shows as dots, with nothing to save");
// In Kiri: a place switched off is hidden once saved, and comes back when switched on.
const sbNote = () => document.querySelector('#statusbar [data-plnote="kafka-ui"]');
check(!!sbNote(), "the status bar note should be there to start with");
document.querySelector('[data-plxplace="note"]')?.click();
check(!sbNote(), "a place switched off should be hidden at once");
check(document.querySelector('[data-plxplace="note"]')?.getAttribute("aria-checked") === "false", "the switch should show the place is off");
document.querySelector('[data-plxplace="note"]')?.click();
check(!!sbNote(), "switching the place on again brings it back");
document.querySelector('[data-plxplace="menu"]')?.click();
check(KIRI_PLUGINS.state.hidden.has("kafka-ui:menu"), "the menu place should be recorded as hidden");
document.querySelector('[data-plxplace="menu"]')?.click();
check(!KIRI_PLUGINS.state.hidden.has("kafka-ui:menu"), "and shown again");
// Permissions and Activity are tabs of the plugin.
document.querySelector('[data-plxtab="permissions"]')?.click();
check(document.querySelector(".settings-body")?.textContent.includes("Show a note in the status bar") && document.querySelector(".settings-body").textContent.includes("What it can't do"), "Permissions tab missing its lines");
document.querySelector('[data-plxtab="activity"]')?.click();
await tick();
check(document.querySelector(".settings-body .plx-act")?.textContent.includes("Allowed"), "the plugin's Activity tab should list its calls");
kiri.on({ type: "plugins", plugins: [pluginFixture] });

// Plugins manager inside Settings (not sidebar) + Activity + Install prompt
check(!document.querySelector('aside [data-plview="plugins"]'), "Plugins manager should be in Settings, not sidebar");
document.querySelector('[data-plset="__manager__"]')?.click();
check(document.querySelector(".settings-body .plmgr")?.textContent.includes("Your plugins"), "Plugins manager did not show Your plugins section");
// Add > "Install from folder…" asks the app for a folder (the share picker's handler must not take the click).
const picksBefore = plSent.filter((m) => m.cmd === "plugin" && m.action === "pick").length;
document.querySelector("[data-pladdmenu]")?.click();
const fromFolder = [...document.querySelectorAll(".menu button")].find((b) => b.textContent.includes("Install from folder"));
check(!!fromFolder, "Add menu should offer Install from folder");
fromFolder?.click();
check(plSent.filter((m) => m.cmd === "plugin" && m.action === "pick").length === picksBefore + 1, "Install from folder should ask the app for a folder");
check(!document.querySelector(".plpop"), "Install from folder must not open the share picker");
check(!document.querySelector(".menu button"), "the Add menu should close after Install from folder");
// The same button in the "Add a plugin" dialog.
document.querySelector("[data-pladdmenu]")?.click();
document.querySelector(".menu [data-plcreatehelp]")?.click();
const dlgPick = document.querySelector("#pldlg [data-plpickdir]");
check(!!dlgPick, "the Create a plugin dialog should offer Install from folder");
dlgPick?.click();
check(plSent.filter((m) => m.cmd === "plugin" && m.action === "pick").length === picksBefore + 2, "the dialog's Install from folder should ask the app for a folder");
check(!document.querySelector("#pldlg"), "the dialog should close after Install from folder");
document.querySelector("#pldlg")?.remove();
if (typeof closeMenu === "function") closeMenu();
const kRow = document.querySelector('.plx-row[data-plopen="kafka-ui"]');
check(kRow?.querySelector(".st")?.textContent.includes("12 lagging"), "a plugin's status note should sit on its row");
check(kRow?.textContent.includes("From a folder") && !kRow.querySelector(".plx-vf"), "an unsigned plugin is From a folder, with no tick");
check(!document.querySelector('[data-plfilter="activity"]'), "Activity is not a kind of plugin: it moved to the menu");
// A plugin that needs its key says so on the row, and opens on Settings.
const needy = { ...pluginFixture, id: "needy", name: "Needy", signed: true, account: { service: "Acme", secret: "token", check: true }, status: null,
  settings: [{ key: "token", label: "API key", help: "", type: "secret", value: "", set: false, choices: [], link: "https://acme.example/keys" }, { key: "zone", label: "Zone", help: "", type: "choice", style: "segmented", choices: ["quick", "named"], value: "quick" }, { key: "domain", label: "Domain", help: "", type: "text", value: "", when: { zone: "named" } }] };
kiri.on({ type: "plugins", plugins: [pluginFixture, needy] });
const nRow = document.querySelector('.plx-row[data-plopen="needy"]');
check(nRow?.textContent.includes("Needs setup") && nRow.querySelector(".st")?.textContent.includes("Add your API key") && !!nRow.querySelector(".plx-vf"), "a plugin with no key should say Needs setup, and a signed one has a tick");
nRow?.click();
check(document.querySelector(".plx-tabs button.on")?.dataset.plxtab === "settings" && !!document.querySelector(".plx-connect"), "a plugin that needs setting up should open on Settings with the connect box");
check(document.querySelector(".plx-connect .lnk")?.dataset.plgo === "url:https://acme.example/keys", "the connect box should link to where the key is made");
check(!document.querySelector('[data-plfield="domain"]'), "a setting whose `when` doesn't hold stays hidden");
document.querySelector('[data-plxset="zone"][data-v="named"]')?.click();
check(!!document.querySelector('[data-plfield="domain"]'), "choosing Named should show Domain");
check(!plSent.some((s) => s.action === "set" && s.id === "needy"), "a choice that brings up an empty setting waits for it: nothing is sent yet");
typeIn("domain", "example.com");
document.querySelector('form[data-plsettings="needy"]')?.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
check(plSent.some((s) => s.action === "set" && s.id === "needy" && s.value?.zone === "named" && s.value?.domain === "example.com"), "the choice and its new setting are saved together");
kiri.on({ type: "plugin-settings-error", id: "needy", errors: { domain: "Not one of your zones" } });
check(!!document.querySelector('[data-plfield="domain"]') && document.querySelector(".settings-body .plerr")?.textContent.includes("Not one of your zones"), "a refusal about the new setting keeps it on screen with the reason");
document.querySelector('[data-plxset="zone"][data-v="quick"]')?.click();
kiri.on({ type: "plugins", plugins: [pluginFixture, { ...needy, settings: needy.settings.map((f) => (f.key === "domain" ? { ...f, value: "example.com" } : f)) }] });
document.querySelector('[data-plxset="zone"][data-v="named"]')?.click();
check(plSent.some((s) => s.action === "set" && s.id === "needy" && s.value?.zone === "named" && Object.keys(s.value).length === 1), "with the setting filled in, the choice saves itself and sends nothing else");
kiri.on({ type: "plugin-settings-error", id: "needy", errors: { zone: "Named needs an account" } });
check(document.querySelector('[data-plxset="zone"][data-v="quick"]')?.getAttribute("aria-checked") === "true" && !document.querySelector('[data-plfield="domain"]'), "a choice the plugin turned down goes back to what is saved");
check([...document.querySelectorAll("#toasts .toast.error")].some((t) => t.textContent.includes("Named needs an account")), "and the reason is shown");
kiri.on({ type: "plugins", plugins: [pluginFixture] });
document.querySelector('[data-plset="__manager__"]')?.click();
// Four rows show; the rest are named in one line. A plugin that is off says so.
const mkp = (i, extra) => ({ ...pluginFixture, id: `plug${i}`, name: `Plugin ${i}`, status: null, ...extra });
kiri.on({ type: "plugins", plugins: [pluginFixture, mkp(1), mkp(2), mkp(3, { on: false, account: { service: "Acme", secret: "token" }, settings: [{ key: "token", label: "API key", type: "secret", value: "", set: false, choices: [] }] }), mkp(4)] });
check(document.querySelectorAll(".plx-row").length === 4 && document.querySelector(".plx-yfoot")?.textContent.trim() === "Plugin 4", "four rows, then the rest by name");
const offRow = document.querySelector('.plx-row[data-plopen="plug3"]');
check(offRow?.querySelector(".plbadge")?.textContent === "Off" && !offRow.querySelector(".st"), "Off comes before Needs setup, and an off plugin has no status");
check(!!offRow?.querySelector("button.plx-name") && !document.querySelector(".plx-row[role]"), "a row's name is a real button, and the row isn't a button around buttons");
document.querySelector("[data-plxall]")?.click();
check(document.querySelectorAll(".plx-row").length === 5 && !document.querySelector(".plx-yfoot"), "Show all shows every row");
document.querySelector("[data-plxall]")?.click();
kiri.on({ type: "plugins", plugins: [pluginFixture] });
// The catalogue: suggestions come from the images you run.
kiri.on({ type: "plugin-catalog", plugins: [
  { id: "kafka-lens", name: "Kafka Lens", publisher: "kiri", verified: true, category: "tools", version: "1.0.0", description: "Look inside topics.", suggest: "*kafka*", source: "directory" },
  { id: "pg-look", name: "PG Look", publisher: "kiri", verified: true, category: "tools", version: "1.0.0", description: "Browse tables.", suggest: "*no-such-image*", source: "directory" },
  { id: "kafka-ui", name: "Kafka UI", publisher: "acme", verified: true, category: "tools", version: "0.2.0", description: "", source: "directory" },
] });
const secTitles = [...document.querySelectorAll(".plx-sech h4")].map((h) => h.textContent.replace(/\d+$/, "").trim());
check(JSON.stringify(secTitles) === JSON.stringify(["Your plugins", "Suggested for what you run", "Tools"]), "catalogue sections: " + JSON.stringify(secTitles));
check(document.querySelector('.plx-cat[data-plopen="kafka-lens"] .why')?.textContent.includes("You run bitnami/kafka:3.8"), "a suggestion should say which image it is for");
check(!document.querySelector('.plx-cat[data-plopen="pg-look"] .why'), "no suggestion without a matching container");
check(document.querySelector('.plx-row[data-plopen="kafka-ui"]')?.textContent.includes("Update 0.2.0"), "a newer catalogue version should show as an update");
kiri.on({ type: "plugin-catalog", plugins: [] });
document.querySelector('[data-plxmenu="page"]')?.click();
document.querySelector('.menu [data-plxact="activity"]')?.click();
await tick();
check(document.querySelector(".settings-body .plx-act")?.textContent.includes("Kafka UI"), "Plugins activity log missing");
kiri.on({ type: "plugin-activity", lines: [{ at: Date.now(), id: "kafka-ui", kind: "http.fetch", ok: false, ms: 1, text: "refused: newest" }, { at: Date.now() - 5000, id: "kafka-ui", kind: "page", ok: true, ms: 1400, text: "older" }] });
const actRows = [...document.querySelectorAll(".plx-act tbody tr")].map((r) => r.textContent);
check(actRows.length === 2 && actRows[0].includes("newest") && actRows[0].includes("Refused") && actRows[1].includes("1.4 s"), "activity is listed as the engine sends it, newest first: " + JSON.stringify(actRows));
document.querySelector('[data-plxaf="problems"]')?.click();
check(document.querySelectorAll(".plx-act tbody tr").length === 1, "Problems shows only what failed");
document.querySelector('[data-plxaf="all"]')?.click();
const many = Array.from({ length: 120 }, (_, i) => ({ at: Date.now() - i * 1000, id: "kafka-ui", kind: "page", ok: true, ms: i, text: `call-${i}` }));
kiri.on({ type: "plugin-activity", lines: many });
const actN = () => document.querySelectorAll(".plx-act tbody tr").length;
const actFoot = () => document.querySelector(".plx-actfoot")?.textContent.replace(/\s+/g, " ") || "";
check(actN() === 15 && actFoot().includes("1–15 of 120 lines"), "activity shows 15 lines a page: " + actN() + " " + actFoot());
check(!document.querySelector(".plx-actwrap .plx-actfoot"), "the pager sits outside the table's scroll box, so it can stay in view");
check(document.querySelector('.plx-actfoot [data-plxpage][aria-current="page"]')?.textContent === "1" && document.querySelector(".plx-actfoot .pager button")?.disabled, "page 1 is current and Newer is off");
document.querySelector('.plx-actfoot .pg[data-plxpage="8"]')?.click();
check(actN() === 15 && actFoot().includes("106–120 of 120") && document.querySelector(".plx-act tbody tr")?.textContent.includes("call-105"), "the last page shows the oldest lines: " + actFoot());
check([...document.querySelectorAll(".plx-actfoot .pager .btn")].pop()?.disabled, "Older is off on the last page");
const sizeSel = document.querySelector(".plx-actfoot [data-plxsize]");
sizeSel.value = "60"; sizeSel.dispatchEvent(new Event("change", { bubbles: true }));
check(actN() === 60 && actFoot().includes("1–60 of 120"), "choosing 60 a page goes back to page 1 with 60 lines: " + actFoot());
{ const s2 = document.querySelector(".plx-actfoot [data-plxsize]"); s2.value = "15"; s2.dispatchEvent(new Event("change", { bubbles: true })); }
// The engine pages: the window asks for one page and shows only the reply to its latest request.
window.plActQuiet = true;
const asked = () => plSent.filter((m) => m.cmd === "plugin" && m.action === "activity").pop()?.value;
const reply = (req, total, extra) => kiri.on({ type: "plugin-activity", id: "", filter: req.filter, offset: req.offset, total, seq: req.seq,
  lines: many.slice(req.offset, Math.min(total, req.offset + req.limit)).filter((l) => req.filter !== "problems" || !l.ok), ...extra });
document.querySelector('[data-plxmenu="page"]')?.click();
document.querySelector('.menu [data-plxact="activity"]')?.click();
const first = asked();
check(first?.offset === 0 && first?.limit === 15 && first?.filter === "all" && first?.seq > 0, "opening Activity asks the engine for page 1: " + JSON.stringify(first));
reply(first, 120, { counts: { "kafka-ui": 120 } });
check(actN() === 15 && actFoot().includes("1–15 of 120 lines"), "an engine page shows the engine's total: " + actFoot());
document.querySelector('.plx-actfoot .pg[data-plxpage="2"]')?.click();
const second = asked();
check(second?.offset === 15 && second?.limit === 15 && second.seq === first.seq + 1, "turning the page asks the engine for that page: " + JSON.stringify(second));
check(actFoot().includes("1–15 of 120"), "the page on screen stays, with its own numbers, until the next one comes: " + actFoot());
reply(first, 120);
check(actFoot().includes("1–15 of 120") && document.querySelector(".plx-act tbody tr")?.textContent.includes("call-0"), "a reply to an earlier request is dropped: " + actFoot());
reply(second, 120);
check(actFoot().includes("16–30 of 120") && document.querySelector(".plx-act tbody tr")?.textContent.includes("call-15"), "the asked-for page is shown: " + actFoot());
// 60 a page: asked from page 1, and a late 15-line reply can't sit under a 60-line footer.
{ const s3 = document.querySelector(".plx-actfoot [data-plxsize]"); s3.value = "60"; s3.dispatchEvent(new Event("change", { bubbles: true })); }
const third = asked();
check(third?.offset === 0 && third?.limit === 60, "a new size asks for page 1 at that size: " + JSON.stringify(third));
reply(second, 120);
check(actN() === 15 && actFoot().includes("16–30 of 120"), "a late reply at the old size is dropped: " + actFoot());
reply(third, 120);
check(actN() === 60 && actFoot().includes("1–60 of 120"), "the 60-line page is shown: " + actFoot());
// The last page, and the list shrinks under it: the window steps back to the new last page.
document.querySelector('.plx-actfoot .pg[data-plxpage="2"]')?.click();
const fourth = asked();
kiri.on({ type: "plugin-activity", id: "", filter: "all", offset: fourth.offset, total: 40, seq: fourth.seq, lines: [] });
const fifth = asked();
check(fifth.seq === fourth.seq + 1 && fifth.offset === 0 && fifth.limit === 60, "an emptied page asks for the new last page: " + JSON.stringify(fifth));
reply(fifth, 40);
check(actN() === 40 && actFoot().includes("1–40 of 40"), "and shows it: " + actFoot());
// A filter is the engine's to apply: the old rows are not shown under the new filter.
document.querySelector('[data-plxaf="problems"]')?.click();
const sixth = asked();
check(sixth?.filter === "problems" && sixth.offset === 0, "a filter asks the engine for page 1 of it: " + JSON.stringify(sixth));
check(actN() === 0 && document.querySelector(".plx-none")?.textContent === "Loading…", "the unfiltered rows are not shown as the filtered ones");
kiri.on({ type: "plugin-activity", id: "", filter: "problems", offset: 0, total: 0, seq: sixth.seq, lines: [] });
check(document.querySelector(".plx-none")?.textContent.includes("Nothing matches"), "a filter with no lines says so");
document.querySelector('[data-plxaf="all"]')?.click();
reply(asked(), 40);
// A plugin's own Activity is its own view: the all-plugins page is not shown there.
KIRI_PLUGINS.state.mgrTab = "installed"; render();
document.querySelector('.plx-row[data-plopen="kafka-ui"] .plx-name')?.click();
const own = asked();
check(own?.offset === 0 && plSent.filter((m) => m.cmd === "plugin" && m.action === "activity").pop().id === "kafka-ui", "opening a plugin asks for its own activity");
document.querySelector('[data-plxtab="activity"]')?.click();
check(actN() === 0 && document.querySelector(".plx-none")?.textContent === "Loading…", "the all-plugins page is not shown as the plugin's");
check(document.querySelector('[data-plxtab="activity"] .n')?.textContent === "120", "the tab's count is the engine's count for the plugin");
kiri.on({ type: "plugin-activity", id: "kafka-ui", filter: "all", offset: 0, total: 3, seq: asked().seq, lines: many.slice(0, 3), counts: { "kafka-ui": 3 } });
check(actN() === 3 && !document.querySelector(".plx-actfoot"), "15 lines or fewer need no pager");
check(document.querySelector('[data-plxtab="activity"] .n')?.textContent === "3", "and the count follows");
window.plActQuiet = false;
document.querySelector('[data-plset="__manager__"]')?.click();
document.querySelector('[data-plxact="page"]')?.click();
kiri.on({ type: "plugin-prompt", plugin: pluginFixture, path: "/tmp/kafka-ui" });
check(!!document.querySelector("#pldlg .plprompt"), "Install prompt dialog did not open");

// N: plugin notice toast
kiri.on({ type: "plugin-notice", id: "kafka-ui", text: "Consumer lag recovered", tone: "good" });
check([...document.querySelectorAll("#toasts .pltoast")].some((t) => t.textContent.includes("Consumer lag recovered")), "plugin notice toast missing");

// A place switched off: its menu item and its notices go.
KIRI_PLUGINS.state.hidden.add("kafka-ui:menu"); KIRI_PLUGINS.state.hidden.add("kafka-ui:notices");
show("containers");
await tick();
const hidMore = document.querySelector('[data-more="c-kafka-1"]');
check(!!hidMore, "container row for the hidden-place check is missing");
if (hidMore) {
  openMenu(hidMore, "c-kafka-1");
  check(!document.querySelector('.menu [data-plact="kafka-ui|lag"]'), "a hidden menu place must not add its item");
  closeMenu();
}
const nToasts = document.querySelectorAll("#toasts .pltoast").length;
kiri.on({ type: "plugin-notice", id: "kafka-ui", text: "Hidden notice", tone: "good" });
check(document.querySelectorAll("#toasts .pltoast").length === nToasts, "a hidden notices place must not show a notice");
KIRI_PLUGINS.state.hidden.delete("kafka-ui:menu"); KIRI_PLUGINS.state.hidden.delete("kafka-ui:notices");

// Boundary 2: zero plugin code in Kiri's window (attribution, XSS escaping, no secret inputs in plugin forms, safe colour, no auto url open)
const xssPlugin = {
  ...pluginFixture,
  id: "xss-test",
  name: "XSS Test",
  mark: { letters: "XT", colour: "red; background:url(javascript:alert(1))", svg: "" },
  places: {
    ...pluginFixture.places,
    section: null,
    page: { label: "XSS", icon: "box", count: null },
  },
};
kiri.on({ type: "plugins", plugins: [pluginFixture, xssPlugin] });
// Trigger a modal action response containing XSS payloads, a disallowed secret form field, and an auto-url attempt
const origOpen = window.open;
let autoOpened = false;
window.open = () => { autoOpened = true; };
kiri.on({
  type: "plugin-result",
  req: "sec-modal-check",
  ok: true,
  result: {},
});
// Open a plugin modal directly via action response to verify attribution footer, escaping, and no secret field
const prevPost = window.webkit.messageHandlers.kiri.postMessage;
window.webkit.messageHandlers.kiri.postMessage = (m) => {
  const o = JSON.parse(m);
  if (o.cmd === "plugin" && o.action === "job" && o.value?.action === "lag") {
    kiri.on({
      type: "plugin-result",
      req: o.value.req,
      ok: true,
      result: {
        url: "javascript:alert(1)",
        modal: {
          title: '<img src=x onerror="window.__pwn=1">Topics',
          blocks: [
            { text: "<scr" + "ipt>window.__pwn=2</scr" + "ipt>Safe text" },
            { form: { id: "phish", submit: "Send", fields: [{ key: "pw", label: "Password", type: "secret" }] } },
          ],
        },
      },
    });
    return;
  }
  prevPost(m);
};
show("containers");
await tick();
const moreBtn2 = document.querySelector('[data-more="c-kafka-1"]');
if (moreBtn2) {
  openMenu(moreBtn2, "c-kafka-1");
  document.querySelector('.menu [data-plact="kafka-ui|lag"]')?.click();
  await tick();
  const dlg = document.querySelector("#pldlg");
  check(!window.__pwn, "XSS payload executed in plugin modal");
  check(!autoOpened, "plugin action response must not auto-open url");
  check(!dlg?.querySelector("script, img[onerror]"), "raw HTML/script element rendered in plugin modal");
  check(!dlg?.querySelector('input[type="password"]'), "plugin modal form must never render password/secret inputs");
  check(dlg?.textContent.includes("Drawn by Kafka UI"), "plugin modal missing permanent 'Drawn by <plugin>' attribution");
}
// A plugin whose account is only needed for one of its ways: cards, then steps, then Ready.
{
  const way = { ...pluginFixture, id: "wayp", name: "Way", signed: true, status: null, places: { status: true },
    account: { service: "Acme", secret: "token", check: false, when: { kind: "named" } },
    settings: [{ key: "token", label: "API token", help: "", type: "secret", value: "", set: false, choices: [], link: "" },
      { key: "kind", label: "How do you want to share?", help: "", type: "choice", style: "cards", choices: ["quick", "named"], value: "quick", options: { quick: { label: "A quick address", help: "No account.", icon: "lightning" }, named: { label: "Your own domain", help: "The same address every time." } } },
      { key: "domain", label: "Choose a domain", help: "The domains in your account.", type: "text", value: "", when: { kind: "named" }, suggest: true }] };
  const wSent = () => plSent.filter((s) => s.cmd === "plugin" && s.id === "wayp");
  kiri.on({ type: "plugins", plugins: [pluginFixture, way] });
  show("settings");
  document.querySelector('[data-plset="__manager__"]')?.click();
  const wRow = document.querySelector('.plx-row[data-plopen="wayp"]');
  check(!wRow?.textContent.includes("Needs setup"), "a plugin whose account isn't needed for the saved way doesn't need setup");
  wRow?.click();
  document.querySelector('[data-plxtab="settings"]')?.click();
  const ways = () => [...document.querySelectorAll(".settings-body .plx-way")];
  check(!!wRow && ways().length === 2, "the plugin's Settings tab should show two way cards");
  if (ways().length === 2) {
  check(!!ways()[0].querySelector(".wi svg") && !ways()[1].querySelector(".wi"), "a card shows its icon when the plugin names one");
  { const ir = ways()[0].querySelector(".wi").getBoundingClientRect(), tr0 = ways()[0].querySelector("b").getBoundingClientRect();
    check(ir.right <= tr0.left && Math.abs(ir.top - tr0.top) < 8, "the icon sits beside the card's words, not above them");
    check(getComputedStyle(ways()[0], "::after").borderTopWidth === "5px" && getComputedStyle(ways()[1], "::after").borderTopWidth !== "5px", "a radio mark shows which way is chosen"); }
  check(ways().length === 2 && ways()[0].textContent.includes("A quick address") && ways()[0].textContent.includes("Ready now") && ways()[0].getAttribute("aria-checked") === "true", "the ways show as cards, with the saved one chosen and ready");
  check(ways()[1].textContent.includes("2 steps to set up"), "the way that needs an account says how many steps it takes");
  check(document.querySelector(".settings-body .plx-ready")?.textContent.includes("Ready to share") && !document.querySelector(".settings-body .plx-step"), "the quick way is ready with no steps");
  check(!document.querySelector('.settings-body [data-plxplace]')?.disabled, "the places can be switched once the plugin is ready");
  ways()[1].click();
  check(wSent().filter((s) => s.action === "set").length === 0, "choosing the way that needs setup sends nothing yet");
  const steps = () => [...document.querySelectorAll(".settings-body .plx-step")];
  check(steps().length === 2 && steps()[0].classList.contains("now") && steps()[1].classList.contains("wait") && !document.querySelector(".settings-body .plx-ready"), "it shows two steps: the account first, the domain waiting");
  check(document.querySelector('.settings-body [data-plxplace]')?.disabled === true && document.querySelector(".settings-body .plx-box.off"), "the places are locked until setup is done");
  typeIn("token", "tok-123");
  document.querySelector('.settings-body .plx-step [data-plxsave]')?.click();
  const s1 = wSent().filter((s) => s.action === "set");
  check(s1.length === 1 && JSON.stringify(s1[0].value) === JSON.stringify({ token: "tok-123" }), "Connect sends the token alone: " + JSON.stringify(s1.map((x) => x.value)));
  kiri.on({ type: "plugin-settings-saved", id: "wayp" });
  kiri.on({ type: "plugins", plugins: [pluginFixture, { ...way, settings: way.settings.map((f) => (f.key === "token" ? { ...f, set: true } : f)) }] });
  const ask = wSent().filter((s) => s.action === "job" && s.value?.kind === "settings.choices").pop();
  check(ask?.value?.key === "domain", "once connected, the plugin is asked for the domains to offer");
  kiri.on({ type: "plugin-result", req: ask?.value?.req, ok: true, result: { choices: ["example.com", "example.dev"] } });
  await tick(); await tick();
  const sel = document.querySelector('.settings-body .plx-step select[data-plfield="domain"]');
  check(steps()[0].classList.contains("done") && steps()[1].classList.contains("now") && sel?.options.length === 2 && sel.value === "example.com", "step two offers the account's domains, with the first chosen");
  if (sel) { sel.value = "example.dev"; sel.dispatchEvent(new Event("change", { bubbles: true })); }
  check(wSent().filter((s) => s.action === "set").length === 1, "picking a domain waits for Save");
  document.querySelector('form[data-plsettings="wayp"]')?.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
  const s2 = wSent().filter((s) => s.action === "set").pop();
  check(s2?.value?.kind === "named" && s2?.value?.domain === "example.dev", "Save sends the way and its domain together: " + JSON.stringify(s2?.value));
  kiri.on({ type: "plugin-settings-saved", id: "wayp" });
  kiri.on({ type: "plugins", plugins: [pluginFixture, { ...way, settings: way.settings.map((f) => (f.key === "token" ? { ...f, set: true } : f.key === "kind" ? { ...f, value: "named" } : f.key === "domain" ? { ...f, value: "example.dev" } : f)) }] });
  check(steps().length === 2 && steps().every((x) => x.classList.contains("done")) && document.querySelector(".settings-body .plx-ready") && !document.querySelector('.settings-body [data-plxplace]')?.disabled, "with both steps done it says Ready and unlocks the places");
  check(ways()[1].textContent.includes("Set up") && ways()[1].getAttribute("aria-checked") === "true", "the card says the way is set up");
  }
  kiri.on({ type: "plugins", plugins: [pluginFixture] });
  document.querySelector('[data-plset="__manager__"]')?.click();
}
window.open = origOpen;

report(fails.length ? fails : ["PASS all plugin places (A-N, settings, forms, manager, install prompt) + security boundaries"]);
})();
