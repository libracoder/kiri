// Settings → Storage: the bar of what uses Kiri's space. It asks the engine
// for its disk usage, splits it into images, running containers, volumes,
// unused data (what Clean up removes) and the rest of the VM disk, and each
// list part opens its view.
const R = [];
const t = (name, fn) => { try { fn(); R.push("PASS " + name); } catch (e) { R.push("FAIL " + name + ": " + e.message); } };
const last = (cmd) => sent.filter((m) => m.type === cmd).at(-1);
const MB = 1_000_000;
const pane = () => document.querySelector(".settings .pane");
const part = (k) => pane().querySelector(`.st-use-bar .st-k-${k}`);
const width = (k) => parseFloat(part(k)?.style.width || "0");

t("opening Storage asks for the disk usage", () => {
  show("settings");
  document.querySelector('[data-stab="storage"]').click();
  if (!last("diskusage")) throw new Error("didn't send diskusage");
  kiri.on({ type: "storage", path: "/Users/me/Kiri", default: "/Users/me/Kiri", custom: false, env: false, state: "ok", used: 98 * MB, free: 495_000_000_000, fs: "apfs", disk_host: 98 * MB, disk_in_use: 1100 * MB, reclaimable: 0, moving: null, error: null, old: null });
  if (pane().querySelector(".st-use")) throw new Error("bar shown before the usage arrived");
});

t("the bar splits the space into its parts", () => {
  kiri.on({
    type: "diskusage",
    LayersSize: 610 * MB,
    Images: [{ RepoTags: ["web:1"], Size: 600 * MB, SharedSize: 0 }, { RepoTags: ["<none>:<none>"], Size: 10 * MB, SharedSize: 0 }],
    Containers: [{ State: "running", SizeRw: 48 * MB }, { State: "exited", SizeRw: 2 * MB }],
    Volumes: [{ UsageData: { Size: 30 * MB } }, { UsageData: { Size: -1 } }],
    BuildCache: [{ Size: 22 * MB }],
  });
  const use = pane().querySelector(".st-use");
  if (!use) throw new Error("no usage bar");
  if (!use.querySelector(".st-use-n").textContent.trim()) throw new Error("no total");
  for (const k of ["img", "ctr", "vol", "unused", "other"]) if (!part(k)) throw new Error("missing part " + k);
  // 1100 MB in the VM: images 600, containers 48, volumes 30, unused 10 + 2 + 22, other the rest.
  const near = (a, b) => Math.abs(a - b) < 0.05;
  if (!near(width("img"), (600 / 1100) * 100)) throw new Error("images width " + width("img"));
  if (!near(width("unused"), (34 / 1100) * 100)) throw new Error("unused width " + width("unused"));
  const sum = ["img", "ctr", "vol", "unused", "other"].reduce((a, k) => a + width(k), 0);
  if (!near(sum, 100)) throw new Error("parts add up to " + sum);
  if (!use.querySelector(".st-mac")) throw new Error("missing the line on what Kiri takes on the host");
  const marks = [...use.querySelectorAll(".st-scale span")].map((x) => x.textContent);
  if (marks.length !== 5 || marks[0] !== "0" || marks[4] !== use.querySelector(".st-use-n").textContent.trim()) throw new Error("scale under the bar: " + marks.join(" | "));
});

t("a list part opens its view", () => {
  const chip = pane().querySelector('.st-chip[data-stview="images"]');
  if (!chip) throw new Error("no Images part to open");
  if (pane().querySelector('span.st-chip[data-stview]')) throw new Error("Unused or Other shouldn't open a view");
  chip.click();
  if (ui.view !== "images") throw new Error("went to " + ui.view);
});

t("Clean up asks for the usage again when it's done", () => {
  show("settings");
  const before = sent.filter((m) => m.type === "diskusage").length;
  kiri.on({ type: "storagepruned", freed: 34 * MB });
  if (sent.filter((m) => m.type === "diskusage").length !== before + 1) throw new Error("didn't refresh the usage");
});

t("no usage from the engine: no bar, the rest of the pane still shows", () => {
  kiri.on({ type: "diskusage" });
  if (pane().querySelector(".st-use")) throw new Error("bar shown without data");
  if (!pane().querySelector("[data-stpick]")) throw new Error("Change… went missing");
});

t("builder cache volume excluded from Volumes, deduped with BuildKit du, and summed with Forge cache", () => {
  show("settings");
  document.querySelector('[data-stab="storage"]').click();
  kiri.on({ type: "storage", path: "/Users/me/Kiri", default: "/Users/me/Kiri", custom: false, env: false, state: "ok", used: 98 * MB, free: 495_000_000_000, fs: "apfs", disk_host: 98 * MB, disk_in_use: 1000 * MB, reclaimable: 0, moving: null, error: null, old: null });
  const forgeId = "a".repeat(64);
  kiri.on({
    type: "diskusage",
    LayersSize: 400 * MB,
    Images: [{ RepoTags: ["alpine:latest"], Size: 400 * MB, SharedSize: 0 }],
    Containers: [],
    Volumes: [
      { Name: "user-data", UsageData: { Size: 80 * MB } },
      { Name: "buildx_buildkit_kiri-build0_state", UsageData: { Size: 200 * MB } },
    ],
    BuildCache: [
      { ID: "k7z4abcdef1234567890abcde", Description: "mount / from exec", Size: 150 * MB },
      { ID: forgeId, Description: "kiri build step, layer aaaaaaaaaaaa", Size: 50 * MB },
    ],
  });
  const near = (a, b) => Math.abs(a - b) < 0.05;
  // Volumes bar should contain ONLY user-data (80 MB), NOT buildx_buildkit_kiri-build0_state (200 MB).
  if (!near(width("vol"), (80 / 1000) * 100)) throw new Error("Volumes included builder volume: width=" + width("vol"));
  // Unused cache = max(150 MB bk du, 200 MB builder vol) + 50 MB Forge = 250 MB (no double count).
  if (!near(width("unused"), (250 / 1000) * 100)) throw new Error("Unused width=" + width("unused"));

  // Forge-only build cache enables Unused Docker data Clean up… even without ui.builderVolume, and shows size.
  ui.builderVolume = null;
  ui.containers = [];
  ui.images = [];
  kiri.on({
    type: "diskusage",
    LayersSize: 400 * MB,
    Images: [{ RepoTags: ["alpine:latest"], Size: 400 * MB, SharedSize: 0 }],
    Containers: [],
    Volumes: [{ Name: "user-data", UsageData: { Size: 80 * MB } }],
    BuildCache: [{ ID: forgeId, Description: "kiri build step, layer aaaaaaaaaaaa", Size: 50 * MB }],
  });
  const pruneBtn = pane().querySelector("[data-stprune]");
  if (!pruneBtn || pruneBtn.disabled) throw new Error("Clean up… should be enabled for Forge-only build cache");
  if (!pane().textContent.includes("50.0 MB")) throw new Error("storagePruneRow should show cache size");

  // Builds tab shows cache size in builderPref().
  ui.builderImage = { Id: "sha256:bk", RepoTags: ["moby/buildkit:buildx-stable-1"], Size: 110 * MB };
  ui.builderVolume = { Name: "buildx_buildkit_kiri-build0_state" };
  document.querySelector('[data-stab="builds"]').click();
  kiri.on({ type: "buildwith", with: "kiri", ask: false, engine: null, taken: true, ready: true });
  kiri.on({ type: "buildersettings", cache_gb: 20, default_cache_gb: 20, idle_secs: 300, state: "stopped", overridden: false });
  if (!pane().textContent.includes("50.0 MB") || !pane().textContent.includes("110.0 MB")) {
    throw new Error("builderPref did not display BuildKit and build cache sizes: " + pane().textContent);
  }
  ui.builderImage = null;
  ui.builderVolume = null;
});

t("Reclaim >2 GiB banner appears, hides on vhdx_sparse:true/moving, and persists dismissal in localStorage across 5s polls", () => {
  try { localStorage.removeItem("kiri.stReclaimDismissed"); } catch {}
  show("settings");
  document.querySelector('[data-stab="storage"]').click();
  const TWO_GIB = 2 * 1024 ** 3;
  const THREE_GB = 3_000_000_000;
  const base = { path: "/Users/me/Kiri", default: "/Users/me/Kiri", custom: false, env: false, state: "ok", used: 10_000_000_000, free: 400_000_000_000, fs: "apfs", disk_host: 10_000_000_000, disk_in_use: 7_000_000_000, moving: null, error: null, old: null };

  // At <= 2 GiB: hidden.
  kiri.on({ type: "storage", ...base, reclaimable: TWO_GIB });
  if (pane().querySelector("[data-streclaimbanner]")) throw new Error("banner should not show at exact 2 GiB");

  // Above 2 GiB with vhdx_sparse === true (sparse VHDX skips offline compaction): hidden.
  kiri.on({ type: "storage", ...base, reclaimable: THREE_GB, vhdx_sparse: true });
  if (pane().querySelector("[data-streclaimbanner]")) throw new Error("banner should hide when vhdx_sparse is true");

  // Above 2 GiB while moving: hidden.
  kiri.on({ type: "storage", ...base, state: "moving", moving: { to: "/tmp/x", phase: "copying", done: 1, total: 2 }, reclaimable: THREE_GB });
  if (pane().querySelector("[data-streclaimbanner]")) throw new Error("banner should hide while moving");

  // Above 2 GiB with vhdx_sparse: false: shown.
  kiri.on({ type: "storage", ...base, reclaimable: THREE_GB, vhdx_sparse: false });
  if (!pane().querySelector("[data-streclaimbanner]")) throw new Error("banner should show when vhdx_sparse is false");

  // Above 2 GiB with vhdx_sparse omitted/undefined: shown.
  kiri.on({ type: "storage", ...base, reclaimable: THREE_GB });
  const banner = pane().querySelector("[data-streclaimbanner]");
  if (!banner || !banner.textContent.includes("Reclaim 3.0 GB")) throw new Error("missing Reclaim 3.0 GB banner: " + banner?.textContent);

  // Dismiss persists across 5s refreshes at same or slightly lower byte count.
  banner.querySelector("[data-streclaimdismiss]").click();
  if (pane().querySelector("[data-streclaimbanner]")) throw new Error("banner stayed visible after dismiss");
  if (localStorage.getItem("kiri.stReclaimDismissed") !== String(THREE_GB)) throw new Error("dismissal not stored in localStorage");
  kiri.on({ type: "storage", ...base, reclaimable: THREE_GB });
  if (pane().querySelector("[data-streclaimbanner]")) throw new Error("5s refresh reopened dismissed banner");
  kiri.on({ type: "storage", ...base, reclaimable: THREE_GB - 100 * MB });
  if (pane().querySelector("[data-streclaimbanner]")) throw new Error("slight reclaimable drop should not reopen dismissed banner");

  // Dropping to <= 2 GiB resets dismissal so crossing > 2 GiB again notifies.
  kiri.on({ type: "storage", ...base, reclaimable: TWO_GIB });
  kiri.on({ type: "storage", ...base, reclaimable: THREE_GB - 500 * MB });
  if (!pane().querySelector("[data-streclaimbanner]")) throw new Error("banner did not reopen after dropping <= 2 GiB and growing > 2 GiB");
  pane().querySelector("[data-streclaimdismiss]").click();

  // Larger new reclaimable byte count notifies again.
  kiri.on({ type: "storage", ...base, reclaimable: THREE_GB + 500 * MB });
  if (!pane().querySelector("[data-streclaimbanner]")) throw new Error("banner did not reopen when reclaimable increased");
  try { localStorage.removeItem("kiri.stReclaimDismissed"); } catch {}
});

report(R);
