// parity: macos windows linux
// window: 1280x800
// Long error messages (including raw backticked CLI commands) stay compact in
// corner toasts with Details/Copy actions, render inline <code> pills instead
// of literal backticks, and stack above a visible import strip without overlap.
const R = [];
const t = (name, fn) => { try { fn(); R.push("PASS " + name); } catch (e) { R.push("FAIL " + name + ": " + e.message); } };

const LONG_ERR =
  "Image kiri-machine-snap/ubuntu:refre was not removed, because the container list may be missing a container that uses it; `docker rmi --force` removes it anyway. " +
  "The container list was damaged; a copy is kept at /var/lib/kiri-daemon/.local/share/kiri/containers.json.corrupt-1795497886-0. " +
  "Kiri deletes nothing on its own until the copy is removed and the engine itself is restarted (`wsl -d kiri -u root kiri-start --restart` in a Windows terminal).";

t("long backticked error renders as a compact toast with inline code and Details/Copy", () => {
  toast("error", LONG_ERR);
  const el = [...document.querySelectorAll("#toasts .toast.error")].at(-1);
  if (!el) throw new Error("missing error toast");
  const txt = el.querySelector(".txt");
  if (txt.textContent.includes("`")) throw new Error("raw backticks leaked into toast: " + txt.textContent);
  if (el.getBoundingClientRect().height > 180) {
    throw new Error("toast too tall for a compact notification: " + Math.round(el.getBoundingClientRect().height) + "px");
  }
  if (!el.querySelector("[data-tdetails]") || !el.querySelector("[data-tcopy]")) {
    throw new Error("long error toast must provide Details and Copy actions");
  }
  sent.length = 0;
  el.querySelector("[data-tcopy]").click();
  const cp = sent.findLast((x) => x.cmd === "copy");
  if (!cp || cp.name !== LONG_ERR) throw new Error("Copy must copy the full untruncated error");

  el.querySelector("[data-tdetails]").click();
  const dlg = document.getElementById("dt");
  if (!dlg) throw new Error("Details button did not open #dt dialog");
  const bodyText = dlg.querySelector(".dt-head p")?.textContent || "";
  if (!bodyText.includes("containers.json.corrupt-1795497886-0")) throw new Error("Details missing full text");
  if (bodyText.includes("`")) throw new Error("raw backticks leaked into Details dialog");
  const codes = [...dlg.querySelectorAll(".dt-head code.tcode")].map((c) => c.textContent);
  if (!codes.includes("docker rmi --force") || !codes.includes("wsl -d kiri -u root kiri-start --restart")) {
    throw new Error("expected inline code pills in Details dialog, got: " + JSON.stringify(codes));
  }
  if (dlg.querySelector(".dt-meta") || dlg.textContent.includes("Reading the log")) {
    throw new Error("Details without op must not show empty log reader");
  }
  // Global diaglogs polls (op === "") must not pollute an op-less Details dialog.
  kiri.on({ type: "diaglogs", op: "", part: "", lines: [{ time: Date.now(), part: "engine", level: "info", msg: "unrelated background log" }] });
  sent.length = 0;
  dlg.querySelector('[data-dt="copy"]').click();
  const dlgCopy = sent.findLast((x) => x.cmd === "copy");
  if (!dlgCopy || dlgCopy.name !== LONG_ERR) {
    throw new Error("Details Copy polluted by global diaglogs: " + JSON.stringify(dlgCopy?.name));
  }
  // Clicking Show in Diagnostics must not crash and must clear a stale op filter when op === "".
  dg.op = "stale-op-123";
  dlg.querySelector('[data-dt="diag"]').click();
  if (document.getElementById("dt")) throw new Error("Show in Diagnostics did not close Details dialog");
  if (ui.view !== "settings" || prefs.tab !== "diagnostics") {
    throw new Error("Show in Diagnostics did not navigate to Settings -> Diagnostics");
  }
  if (dg.op !== "") throw new Error("Show in Diagnostics kept stale op filter: " + dg.op);

  // Clicking Show in Diagnostics with an op must preserve and pass that op.
  detailsDialog("Engine failed: connection refused", "op-42");
  const dlgOp = document.getElementById("dt");
  if (!dlgOp) throw new Error("op Details dialog did not open");
  dlgOp.querySelector('[data-dt="diag"]').click();
  if (document.getElementById("dt")) throw new Error("op Show in Diagnostics did not close dialog");
  if (dg.op !== "op-42") throw new Error("Show in Diagnostics lost op id: " + dg.op);
  detailsDialog("Second error", "");
  if (!document.getElementById("dt")) throw new Error("second Details dialog did not open");
  document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
  if (document.getElementById("dt")) throw new Error("Escape did not close Details dialog");
  show("containers");
});

t("toastSummary avoids splitting inside backticks or UTF-16 surrogate pairs", () => {
  const semiInCode = "Could not run `sh -c 'echo alpha; echo beta; echo gamma'` in machine ubuntu because the helper failed; " + "x".repeat(120);
  const s1 = toastSummary(semiInCode);
  if ((s1.match(/`/g) || []).length % 2 !== 0) throw new Error("unmatched backtick in summary: " + s1);
  if (!s1.includes("`sh -c 'echo alpha; echo beta; echo gamma'`")) throw new Error("split inside backticked command: " + s1);

  const cutInCode = "prefix `" + "very-long-command-".repeat(12) + "` trailing";
  const s2 = toastSummary(cutInCode);
  if ((s2.match(/`/g) || []).length % 2 !== 0) throw new Error("unmatched backtick after cutoff: " + s2);
  if (s2 !== "prefix…") throw new Error("expected cutoff before opening backtick, got: " + s2);

  const leadingCode = "`" + "very-long-command-".repeat(12) + "`";
  const sLead = toastSummary(leadingCode);
  if ((sLead.match(/`/g) || []).length !== 2 || !sLead.startsWith("`") || !sLead.endsWith("…`")) {
    throw new Error("leading backticked command lost code formatting: " + sLead);
  }
  if (!toastInlineHtml(sLead).includes('<code class="tcode">') || toastInlineHtml(sLead).includes("`")) {
    throw new Error("leading backticked command did not render as inline code: " + toastInlineHtml(sLead));
  }

  const emojiErr = "a".repeat(163) + "🚀" + "b".repeat(40);
  const s3 = toastSummary(emojiErr);
  if (/[\uD800-\uDBFF](?![\uDC00-\uDFFF])|(?<![\uD800-\uDBFF])[\uDC00-\uDFFF]/.test(s3)) {
    throw new Error("lone UTF-16 surrogate in summary: " + JSON.stringify(s3));
  }
});

t("existing corner toast repositions when context strip appears later", () => {
  $("toasts").innerHTML = "";
  show("containers");
  toast("error", "Short error before context strip");
  const el = [...document.querySelectorAll("#toasts .toast.error")].at(-1);
  kiri.on({ type: "status", context: "desktop-linux", ours: "kiri", app: "Kiri", running: true });
  const strip = $("impstrip");
  if (!strip || strip.hidden || !strip.classList.contains("ctx")) {
    throw new Error("expected visible ctx #impstrip");
  }
  const sr = strip.getBoundingClientRect(), tr = el.getBoundingClientRect();
  if (tr.bottom > sr.top + 0.5) {
    throw new Error(`existing toast overlaps ctx strip: toast.bottom=${tr.bottom} strip.top=${sr.top}`);
  }
  kiri.on({ type: "status", context: "kiri", ours: "kiri", app: "Kiri", running: true });
});

t("corner toast stacks above a visible import strip without covering Review", () => {
  kiri.on({ type: "importsources", sources: [{ id: "desktop-linux", label: "Docker Desktop", running: true }] });
  kiri.on({
    type: "inventory",
    source: "desktop-linux",
    images: [{ name: "alpine:latest", size: 8000000 }],
    volumes: [],
    containers: [],
  });
  const strip = $("impstrip");
  if (!strip || strip.hidden) throw new Error("expected visible #impstrip");
  toast("error", "Could not remove snapshot: `docker rmi --force` failed");
  const el = [...document.querySelectorAll("#toasts .toast.error")].at(-1);
  const sr = strip.getBoundingClientRect(), tr = el.getBoundingClientRect();
  if (tr.bottom > sr.top + 0.5) {
    throw new Error(`toast overlaps import strip: toast.bottom=${tr.bottom} strip.top=${sr.top}`);
  }
  const code = el.querySelector(".txt code.tcode");
  if (!code || code.textContent !== "docker rmi --force") {
    throw new Error("short toast did not format inline backtick code");
  }
});

report(R);
