// parity: macos windows linux
// Interactive xterm.js scroll, carriage-return overwrite, and sizing across
// Container Detail Terminal (`termEl`) and the built-in `xterm.js` drawer (`ht`).
(async () => {
  const R = [];
  const t = async (name, fn) => {
    try { await fn(); R.push("PASS " + name); }
    catch (e) { R.push("FAIL " + name + ": " + e.message); }
  };
  const ok = (c, m) => { if (!c) throw new Error(m); };
  const tick = (ms = 20) => new Promise((r) => setTimeout(r, ms));
  const b64 = (s) => btoa(String.fromCharCode(...new TextEncoder().encode(s)));
  const decode = (s) => new TextDecoder().decode(Uint8Array.from(atob(s), (c) => c.charCodeAt(0)));
  const cterms = (name) => sent.filter((s) => s.type === "cterm" && s.name === name);
  const terms = (name) => sent.filter((s) => s.type === "term" && s.name === name);

  show("containers");
  openDetail("a1");
  setTab("terminal");
  await tick(30);

  const content = document.getElementById("content");
  const inBounds = () => {
    const cr = content.getBoundingClientRect();
    const tr = termEl.getBoundingClientRect();
    return tr.top >= cr.top && tr.bottom <= cr.bottom + 1;
  };

  await t("opening Terminal starts an interactive cterm PTY sized to the viewport", () => {
    const opens = cterms("open");
    ok(opens.length === 1, "expected 1 cterm open, got " + opens.length);
    ok(opens[0].value.container === "a1" && opens[0].value.login === false, "unexpected open payload: " + JSON.stringify(opens[0]));
    ok(opens[0].value.cols > 10 && opens[0].value.rows > 2, "invalid cols/rows: " + JSON.stringify(opens[0].value));
    ok(inBounds(), "termEl clipped outside #content");
    for (const sc of [0.95, 1.0, 1.15]) {
      prefs.scale = sc;
      applyPrefs();
      ctFit();
      const hr = termEl.querySelector(".ctx").getBoundingClientRect();
      const sr = termEl.querySelector(".xterm-screen").getBoundingClientRect();
      ok(sr.bottom <= hr.bottom + 0.5, `bottom row clipped at scale=${sc}: screen.bottom=${sr.bottom} > ctx.bottom=${hr.bottom}`);
    }
    prefs.scale = 1.0;
    applyPrefs();
    ctFit();
  });

  await t("bare carriage return (apt lock/progress updates) overwrites in place instead of concatenating", async () => {
    const sid = ct.sid;
    kiri.on({ type: "cterm", ev: "data", id: sid, b64: b64("Waiting for cache lock... 0s\rWaiting for cache lock... 1s\rWaiting for cache lock... 2s\r\n") });
    await tick(20);
    const line0 = ct.term.buffer.active.getLine(0)?.translateToString(true) || "";
    ok(line0 === "Waiting for cache lock... 2s", `expected clean CR overwrite, got ${JSON.stringify(line0)}`);
  });

  await t("long 150-line output populates xterm scrollback, preserves manual scroll-up, and snaps back on input", async () => {
    const sid = ct.sid;
    const longLs = Array.from({ length: 150 }, (_, i) => `drwxr-xr-x  2 root root 4096 entry-${String(i).padStart(3, "0")}`).join("\r\n") + "\r\n$ ";
    kiri.on({ type: "cterm", ev: "data", id: sid, b64: b64(longLs) });
    for (let i = 0; i < 30 && ct.term.buffer.active.baseY <= 20; i++) await tick(10);
    ok(ct.term.buffer.active.baseY > 20, "container xterm scrollback did not populate");
    ok(ct.term.buffer.active.viewportY === ct.term.buffer.active.baseY, "did not follow bottom output");
    ok(inBounds(), "termEl overflowed #content after 150 lines");

    ct.term.scrollToTop();
    ok(ct.term.buffer.active.viewportY === 0, "container xterm did not scroll to top");

    // Incoming output and DSR cursor-position queries while scrolled up must not yank the user back to the bottom.
    kiri.on({ type: "cterm", ev: "data", id: sid, b64: b64("background line\r\n\x1b[6n") });
    await tick(20);
    ok(ct.term.buffer.active.viewportY === 0, "incoming data or DSR query yanked scrolled-up viewport");

    // Typing snaps back to the bottom and sends bytes to cterm.
    ct.term.input("pwd\r");
    await tick(10);
    ok(ct.term.buffer.active.viewportY === ct.term.buffer.active.baseY, "typing did not snap back to bottom");
    ok(decode(cterms("input").at(-1).value) === "pwd\r", "input not sent to cterm");
  });

  await t("built-in xterm drawer keeps container terminal in bounds, handles progressive shells, and snaps to prompt on ls", async () => {
    document.querySelector("#statusbar [data-htterm]").click();
    ok(terms("shells").length === 1, "shells not requested");
    kiri.on({ type: "term", ev: "shells", default: "/bin/zsh", shells: [{ id: "/bin/zsh", label: "zsh", group: "" }] });
    kiri.on({ type: "term", ev: "shells", default: "/bin/zsh", shells: [{ id: "/bin/zsh", label: "zsh", group: "" }, { id: "wsl:Ubuntu", label: "WSL · Ubuntu", group: "WSL" }] });
    ok(terms("open").length === 1 && ht.tabs.length === 1, "progressive shells update must keep single tab");
    await tick();

    ok(inBounds(), "container terminal clipped when bottom terminal drawer is open");

    const pane = ht.panes.get(terms("open")[0].id);
    const xtermOut = Array.from({ length: 120 }, (_, i) => `item-${i}`).join("\r\n") + "\r\n$ ";
    kiri.on({ type: "term", ev: "data", id: pane.id, b64: b64(xtermOut) });
    for (let i = 0; i < 30 && pane.term.buffer.active.baseY <= 20; i++) await tick(10);
    ok(pane.term.buffer.active.baseY > 20, "xterm scrollback did not populate");

    pane.term.scrollToTop();
    ok(pane.term.buffer.active.viewportY === 0, "xterm did not scroll to top");

    pane.term.input("ls\r");
    ok(pane.term.buffer.active.viewportY === pane.term.buffer.active.baseY, "typing in xterm did not snap to bottom");

    const afterLs = Array.from({ length: 80 }, (_, i) => `file-${i}`).join("\r\n") + "\r\n$ ";
    kiri.on({ type: "term", ev: "data", id: pane.id, b64: b64(afterLs) });
    for (let i = 0; i < 30 && pane.term.buffer.active.baseY <= 150; i++) await tick(10);
    ok(pane.term.buffer.active.viewportY === pane.term.buffer.active.baseY, "xterm did not keep bottom prompt visible after ls output");
  });

  report(R);
})();
