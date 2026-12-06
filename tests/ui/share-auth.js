// Password protection for Kiri Share: Share view form, generated passcode,
// container menu dialog, lock badges, live sharelock toggle, pause/resume, and
// sign-in queuing.
kiri.on({ type: "status", version: "0.1.4", dev: true, share: true, app: "Kiri Dev", ours: "kiri-dev", context: "kiri-dev" });
const R = [];
const t = (name, fn) => { try { fn(); R.push("PASS " + name); } catch (e) { R.push("FAIL " + name + ": " + e.message); } };
const eq = (a, b, m) => { if (JSON.stringify(a) !== JSON.stringify(b)) throw new Error(m + ": got " + JSON.stringify(a) + " want " + JSON.stringify(b)); };

t("Share form: Require password reveals generated passcode, Copy, and sends auth", () => {
  show("share");
  eq(!!$("sh-new"), true, "form exists");
  eq(!!$("sh-pw-val"), false, "passcode input hidden until toggled");
  $("sh-pw-on").checked = true;
  $("sh-pw-on").dispatchEvent(new Event("change", { bubbles: true }));
  const inp = $("sh-pw-val");
  eq(!!inp, true, "passcode input revealed");
  const first = inp.value;
  eq(/^[a-z2-9]{4}-[a-z2-9]{4}-[a-z2-9]{4}$/.test(first), true, "generated passcode format: " + first);
  $("sh-pw-regen").click();
  const second = $("sh-pw-val").value;
  eq(/^[a-z2-9]{4}-[a-z2-9]{4}-[a-z2-9]{4}$/.test(second) && second !== first, true, "regenerated passcode differs");

  sent.length = 0;
  $("sh-pw-copy").click();
  eq(sent.filter((x) => x.type === "copy").map((x) => x.name), [second], "Copy sends generated passcode");

  $("sh-new-target").value = "3000";
  $("sh-new-target").dispatchEvent(new Event("input", { bubbles: true }));
  $("sh-new-name").value = "demo";
  $("sh-new-name").dispatchEvent(new Event("input", { bubbles: true }));
  $("sh-pw-val").value = "alice:s3cr3t";
  $("sh-pw-val").dispatchEvent(new Event("input", { bubbles: true }));

  sent.length = 0;
  $("sh-new").dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
  const msg = sent.find((x) => x.type === "share");
  eq([msg.name, msg.value], ["3000", { name: "demo", auth: "alice:s3cr3t" }], "submits share payload with name and auth");
  eq([$("sh-new-target").value, $("sh-pw-on").checked, !!$("sh-pw-val")], ["", false, false], "resets form after submit");
});

t("protected state renders Password protected badges without leaking passcode in rows/events", () => {
  kiri.on({ type: "share", id: 40, source: "3000", target: "localhost:3000", name: "demo", state: "connecting", protected: true });
  kiri.on({ type: "share", id: 40, state: "live", url: "https://demo-abcd.runkiri.cloud" });
  const modal = $("sh-modal");
  eq(!!modal, true, "opens live share modal");
  eq(modal.querySelector("[data-mpw]")?.checked, true, "modal Require password checked");
  eq(modal.querySelector("[data-mpwval]")?.value, "alice:s3cr3t", "modal shows in-session passcode for copying");
  eq(modal.textContent.includes("Password protected"), true, "modal subtitle shows Password protected");

  modal.remove();
  show("share");
  const row = document.querySelector('.sh-row[data-shrow="40"]');
  eq(row.querySelector("b")?.textContent, "3000", "row title keeps bare name inside <b>");
  eq(row.querySelector(".sh-lock")?.textContent.trim(), "Password protected", "row renders lock badge");
  eq(row.textContent.includes("s3cr3t"), false, "row must not render secret");

  row.querySelector(".sh-main").click();
  eq($("sh-panewho")?.querySelector(".sh-lock")?.textContent.trim(), "Password protected", "detail pane renders lock badge");
  $("sh-pane")?.querySelector("[data-shclose]")?.click();

  shCard("list");
  eq(document.querySelector('[data-mrow="40"] .sh-lock')?.textContent.trim(), "Password protected", "corner list renders lock badge");
  $("sh-modal")?.remove();
});

t("live modal toggles and updates protection via sharelock command", () => {
  shModal(40);
  const modal = $("sh-modal");
  const valInp = modal.querySelector("[data-mpwval]");
  valInp.value = "next-pass";
  valInp.dispatchEvent(new Event("input", { bubbles: true }));
  sent.length = 0;
  modal.querySelector("[data-mpwset]").click();
  eq(sent.filter((x) => x.type === "sharelock"), [{ type: "sharelock", cmd: "sharelock", id: "40", value: "next-pass" }], "Save sends string id and new passcode");

  sent.length = 0;
  const chk = modal.querySelector("[data-mpw]");
  chk.checked = false;
  chk.dispatchEvent(new Event("change", { bubbles: true }));
  eq(sent.filter((x) => x.type === "sharelock"), [{ type: "sharelock", cmd: "sharelock", id: "40", value: null }], "unchecking sends null to remove protection");

  kiri.on({ type: "share", id: 40, protected: false });
  eq($("sh-modal").querySelector("[data-mpw]")?.checked, false, "checkbox updates on event");
  eq(!!$("sh-modal").querySelector("[data-mpwval]"), false, "input hides when unprotected");
  eq(document.querySelector('.sh-row[data-shrow="40"] .sh-lock'), null, "badge removed when unprotected");

  sent.length = 0;
  const chk2 = $("sh-modal").querySelector("[data-mpw]");
  chk2.checked = true;
  chk2.dispatchEvent(new Event("change", { bubbles: true }));
  const lockMsg = sent.find((x) => x.type === "sharelock");
  eq([lockMsg.id, /^[a-z2-9]{4}-[a-z2-9]{4}-[a-z2-9]{4}$/.test(lockMsg.value)], ["40", true], "re-enabling generates and sends passcode");
  kiri.on({ type: "share", id: 40, protected: true });
  eq(!!$("sh-modal").querySelector("[data-mpwval]")?.value, true, "modal displays new generated passcode");
  sent.length = 0;
  $("sh-modal").querySelector("[data-mpwcopy]").click();
  eq(sent.filter((x) => x.type === "copy").map((x) => x.name), [lockMsg.value], "Copy button copies live passcode");
  $("sh-modal").remove();
});

t("pause and resume on a protected link keeps protection instead of dropping it", () => {
  show("share");
  const curPass = sh.pass.get(40);
  eq(!!curPass, true, "in-memory passcode present before pause");
  document.querySelector('[data-shpause="40"]').click();
  kiri.on({ type: "share", id: 40, state: "ended" });
  sent.length = 0;
  document.querySelector('[data-shresume="40"]').click();
  const res = sent.find((x) => x.type === "share");
  eq([res.name, res.value], ["3000", { name: "demo-abcd", auth: curPass }], "resume preserves subdomain and passcode");
  kiri.on({ type: "share", id: 41, source: "3000", target: "localhost:3000", state: "connecting", protected: true });
  eq(sh.items.has(40), false, "old paused row replaced");
  eq(sh.pass.get(41), curPass, "resumed link inherits saved passcode");
});

t("container Share with password button opens dialog and queues auth for sign-in", () => {
  const c = { Id: "c9", Names: ["/notes"], Image: "nginx:alpine", State: "running", Status: "Up 5 mins", Created: Date.now() / 1000 - 300, Ports: [{ PublicPort: 9090, PrivatePort: 80, Type: "tcp" }], Labels: {} };
  ui.containers.push(c);
  show("containers");
  openDetail("c9");
  const pwBtn = document.querySelector('#content .dacts [data-sharepw="c9"]');
  eq([!!pwBtn, pwBtn?.getAttribute("aria-label")], [true, "Share with password…"], "lock share button present on container detail");
  pwBtn.click();
  const dlg = $("sh-askdlg");
  eq(!!dlg, true, "password dialog opened");
  const dlgInp = $("sh-dlg-pwval");
  eq(/^[a-z2-9]{4}-[a-z2-9]{4}-[a-z2-9]{4}$/.test(dlgInp.value), true, "dialog pre-filled with generated passcode");
  dlgInp.value = "team-code";

  // Simulate signed-out user: confirm opens sign-in and keeps pending auth until shareaccount arrives.
  sh.account = { signedIn: false };
  sent.length = 0;
  dlg.querySelector("[data-go]").click();
  eq(!!$("sh-askdlg"), false, "dialog closed");
  eq([sh.pending, sent.filter((x) => x.type === "share").length], ["notes", 0], "queues share waiting for sign-in");
  $("sh-signin")?.remove();
  kiri.on({ type: "shareaccount", signedIn: true, login: "octo", session: "s1" });
  const msg = sent.find((x) => x.type === "share" && x.name === "notes");
  eq(msg?.value, { name: "", auth: "team-code" }, "completing sign-in starts share with queued password");
});

t("Kubernetes pod prompt also supports Require password", () => {
  const p = { ns: "default", name: "solo", ip: "10.42.0.50", labels: {}, status: "Running", phase: "Running", ready: "1/1", allReady: true, restarts: 0, containers: [{ name: "app", image: "nginx", state: "running", ports: [{ containerPort: 8080, protocol: "TCP" }] }] };
  k8s.pods = [p];
  sh.account = { signedIn: true };
  sent.length = 0;
  kConfirmPod(p, [{ port: 8080 }]);
  eq($("k-pod-pwrow")?.hidden, true, "pod password row hidden initially");
  $("k-pod-pw").checked = true;
  $("k-pod-pw").dispatchEvent(new Event("change", { bubbles: true }));
  eq($("k-pod-pwrow")?.hidden, false, "pod password row reveals when checked");
  $("k-pod-pwval").value = "pod-secret";
  document.querySelector(".scrim .dialog [data-go]").click();
  const kmsg = sent.find((x) => x.type === "k8sshare");
  eq(kmsg?.value?.auth, "pod-secret", "k8sshare payload includes auth");
});

t("closing password dialog does not leak capture Escape listener", () => {
  const c11 = { Id: "c11", Names: ["/escprobe"], Image: "nginx:alpine", State: "running", Status: "Up 2 mins", Created: Date.now() / 1000 - 120, Ports: [{ PublicPort: 9191, PrivatePort: 80, Type: "tcp" }], Labels: {} };
  ui.containers.push(c11);
  openDetail("c11");
  document.querySelector('#content .dacts [data-sharepw="c11"]').click();
  eq(!!$("sh-askdlg"), true, "password dialog opened");
  $("sh-askdlg").querySelector("[data-close]").click();
  eq(!!$("sh-askdlg"), false, "password dialog closed via Cancel");

  // Reopen and close via Escape as well, then ensure bubble-phase Escape still works on subsequent dialogs.
  document.querySelector('#content .dacts [data-sharepw="c11"]').click();
  document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
  eq(!!$("sh-askdlg"), false, "password dialog closed via Escape");

  kConfirmPod(k8s.pods[0], [{ port: 8080 }]);
  let bubbled = 0;
  const probe = (ev) => { if (ev.key === "Escape") bubbled += 1; };
  document.addEventListener("keydown", probe);
  document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
  document.removeEventListener("keydown", probe);
  eq([bubbled, !!document.querySelector(".scrim")], [1, false], "subsequent Escape reaches bubble listeners and closes new modal");
});

t("failed publish and ended errors clear pending/starting passcode state", () => {
  const c10 = { Id: "c10", Names: ["/nopub"], Image: "nginx:alpine", State: "running", Status: "Up 2 mins", Created: Date.now() / 1000 - 120, Ports: [], Labels: {} };
  ui.containers.push(c10);
  sh.account = { signedIn: true };
  openDetail("c10");
  document.querySelector('#content .dacts [data-sharepw="c10"]').click();
  $("sh-dlg-pwval").value = "aborted-pass";
  sent.length = 0;
  $("sh-askdlg").querySelector("[data-go]").click();
  eq([sent.some((x) => x.type === "listening" && x.id === "c10"), sh.pendingOpts.has("nopub")], [true, true], "queues pendingOpts while listening check runs");

  kiri.on({ type: "listening", id: "c10", ports: [] });
  eq([sh.pendingOpts.has("nopub"), sh.startingPass.has("nopub")], [false, false], "failed publish clears pendingOpts and startingPass");

  c10.Ports = [{ PublicPort: 7070, PrivatePort: 80, Type: "tcp" }];
  render();
  sent.length = 0;
  document.querySelector('#content .dacts [data-sharec="nopub"]').click();
  const follow = sent.find((x) => x.type === "share" && x.name === "nopub");
  eq(follow?.value, "", "later unprotected share does not inherit aborted password");

  shStart("temp-svc", { code: "stale-pw" });
  eq(sh.startingPass.has("temp-svc"), true, "startingPass recorded before connecting");
  kiri.on({ type: "share", id: 99, source: "temp-svc", target: "temp-svc", state: "ended", error: true, reason: "boom" });
  eq(sh.startingPass.has("temp-svc"), false, "ended event clears startingPass when connecting never arrived");
});

t("Share password panels use 18px checkbox, inline 14px lock icon, and green tint across dark and light themes", () => {
  const ok = (c, m) => { if (!c) throw new Error(m); };
  const finishTransitions = (root) => {
    void root.offsetHeight;
    for (const a of root.getAnimations({ subtree: true })) {
      if (typeof CSSTransition !== "undefined" && a instanceof CSSTransition) a.finish();
    }
  };
  const checkPanel = (panel, chk, on, theme, label) => {
    finishTransitions(panel);
    const wantTone = theme === "dark" ? "rgb(63, 182, 139)" : "rgb(30, 122, 87)";
    const cs = getComputedStyle(panel);
    const ccs = getComputedStyle(chk);
    const r = chk.getBoundingClientRect();
    eq(panel.classList.contains("sh-pw"), true, `${label}: has .sh-pw`);
    eq(panel.classList.contains("on"), on, `${label}: .on state`);
    eq(ccs.appearance, "none", `${label}: custom checkbox appearance`);
    eq([Math.round(r.width), Math.round(r.height), ccs.borderRadius], [18, 18, "5px"], `${label}: 18px rounded checkbox`);
    const after = getComputedStyle(chk, "::after");
    if (on) {
      const wantTick = theme === "dark" ? "rgb(15, 20, 25)" : "rgb(255, 255, 255)";
      eq(ccs.backgroundColor, wantTone, `${label}: checked box uses green tone`);
      ok(after.content !== "none", `${label}: checkmark ::after rendered when checked`);
      eq([after.borderLeftWidth, after.borderBottomWidth, after.borderBottomColor], ["2px", "2px", wantTick], `${label}: checkmark stroke and contrast`);
      ok(cs.boxShadow.includes(wantTone) && cs.boxShadow.includes("3px") && cs.boxShadow.includes("inset"), `${label}: inset 3px green bar (${cs.boxShadow})`);
    } else {
      ok(ccs.backgroundColor !== wantTone, `${label}: unchecked box is not filled green`);
      eq(after.content, "none", `${label}: checkmark ::after hidden when unchecked`);
      eq(cs.boxShadow, "none", `${label}: no inset bar when off`);
    }
    const span = panel.querySelector(".sh-pw-chk span");
    const svg = panel.querySelector(".sh-pw-chk svg");
    const scs = getComputedStyle(span);
    const svgRect = svg.getBoundingClientRect();
    const spanRect = span.getBoundingClientRect();
    eq([scs.display, scs.alignItems], ["flex", "center"], `${label}: label span flex aligned`);
    eq([Math.round(svgRect.width), Math.round(svgRect.height)], [14, 14], `${label}: 14px lock icon`);
    const midDelta = Math.abs((svgRect.top + svgRect.height / 2) - (spanRect.top + spanRect.height / 2));
    ok(midDelta <= 1.5, `${label}: lock icon aligned on text line (delta=${midDelta.toFixed(2)})`);
    eq(getComputedStyle(svg).color, wantTone, `${label}: lock icon uses ${theme} green ink`);
    return { bg: cs.backgroundColor, border: cs.borderTopColor };
  };

  try {
    for (const theme of ["dark", "light"]) {
      document.documentElement.dataset.theme = theme;

      // 1. Share page form panel
      sh.form = { target: "", name: "", pwOn: false, pwVal: "" };
      show("share");
      const formPanel = document.querySelector("#sh-new .sh-new-opts");
      const formOff = checkPanel(formPanel, $("sh-pw-on"), false, theme, `${theme} form off`);
      $("sh-pw-on").checked = true;
      $("sh-pw-on").dispatchEvent(new Event("change", { bubbles: true }));
      const formOn = checkPanel(document.querySelector("#sh-new .sh-new-opts"), $("sh-pw-on"), true, theme, `${theme} form on`);
      ok(formOn.bg !== formOff.bg && formOn.border !== formOff.border, `${theme} form: on wash/border intensifies`);

      // 2. Link card #sh-modal panel
      kiri.on({ type: "share", id: 42, source: "3000", target: "localhost:3000", state: "live", url: "https://demo-42.runkiri.cloud", protected: false });
      shModal(42);
      const modalOff = checkPanel(document.querySelector("#sh-modal .sh-dlg-pw"), $("sh-modal").querySelector("[data-mpw]"), false, theme, `${theme} modal off`);
      kiri.on({ type: "share", id: 42, protected: true });
      const modalOn = checkPanel(document.querySelector("#sh-modal .sh-dlg-pw"), $("sh-modal").querySelector("[data-mpw]"), true, theme, `${theme} modal on`);
      ok(modalOn.bg !== modalOff.bg && modalOn.border !== modalOff.border, `${theme} modal: on wash/border intensifies`);
      $("sh-modal")?.remove();

      // 3. Kubernetes pod dialog panel
      kConfirmPod(k8s.pods[0], [{ port: 8080 }]);
      const podPanel = document.querySelector(".scrim .sh-dlg-pw");
      const podOff = checkPanel(podPanel, $("k-pod-pw"), false, theme, `${theme} pod dialog off`);
      $("k-pod-pw").checked = true;
      $("k-pod-pw").dispatchEvent(new Event("change", { bubbles: true }));
      const podOn = checkPanel(podPanel, $("k-pod-pw"), true, theme, `${theme} pod dialog on`);
      ok(podOn.bg !== podOff.bg && podOn.border !== podOff.border, `${theme} pod dialog: on wash/border intensifies`);
      document.querySelector(".scrim")?.remove();
    }

    // RTL flips the 3px inset bar to the start (right) edge.
    document.documentElement.dataset.theme = "dark";
    document.documentElement.setAttribute("dir", "rtl");
    sh.form = { target: "", name: "", pwOn: true, pwVal: "abcd-efgh-ijkl" };
    show("share");
    const rtlPanel = document.querySelector("#sh-new .sh-new-opts");
    finishTransitions(rtlPanel);
    const rtlShadow = getComputedStyle(rtlPanel).boxShadow;
    ok(rtlShadow.includes("-3px") && rtlShadow.includes("inset"), `RTL flips inset bar to start edge (${rtlShadow})`);
  } finally {
    document.documentElement.removeAttribute("data-theme");
    document.documentElement.removeAttribute("dir");
    $("sh-modal")?.remove();
    document.querySelector(".scrim")?.remove();
    sh.form = { target: "", name: "", pwOn: false, pwVal: "" };
  }
});

report(R);
