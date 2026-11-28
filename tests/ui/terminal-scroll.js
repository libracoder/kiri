// parity: macos windows linux
// Terminal scroll & live-streaming UX across Container Detail Terminal (`termEl`)
// and the built-in `xterm.js` drawer (`ht`):
// 1. Long `ls` output in Container Terminal keeps `#term-form` (`#term-in`)
//    fully visible inside `#content` (never clipped below an outer scrollbar),
//    including when the bottom `#htdrawer` is open.
// 2. Scrolling up in `termEl` and typing, recalling history, or pressing Enter
//    immediately snaps back to the prompt (`scrollOnUserInput` parity).
// 3. Live `exec-out` chunks render incrementally without leaking `PS1_MARK`,
//    respect manual scroll-up mid-stream, and avoid re-forking `id`/`hostname`
//    once `user` and `host` are known.
// 4. Scrolling up in the `xterm.js` drawer and typing immediately jumps to the
//    bottom prompt and follows long `ls` output cleanly, and a progressive
//    `shells` update refreshes the list without opening duplicate tabs.

(async () => {
  const R = [];
  const t = async (name, fn) => {
    try { await fn(); R.push("PASS " + name); }
    catch (e) { R.push("FAIL " + name + ": " + e.message); }
  };
  const ok = (c, m) => { if (!c) throw new Error(m); };
  const tick = (ms = 20) => new Promise((r) => setTimeout(r, ms));
  const b64 = (s) => btoa(String.fromCharCode(...new TextEncoder().encode(s)));
  const execs = () => sent.filter((s) => s.type === "exec");
  const terms = (name) => sent.filter((s) => s.type === "term" && s.name === name);

  show("containers");
  openDetail("a1");
  setTab("terminal");
  await tick();

  const input = document.getElementById("term-in");
  const form = document.getElementById("term-form");
  const content = document.getElementById("content");
  const outEl = document.getElementById("term-out");
  const inBounds = () => {
    const cr = content.getBoundingClientRect();
    const fr = form.getBoundingClientRect();
    return fr.top >= cr.top && fr.bottom <= cr.bottom + 1;
  };
  const atTermBottom = () => termEl.scrollHeight - termEl.scrollTop - termEl.clientHeight < 4;

  await t("initial probe caches user/host so commands skip extra subshell forks", () => {
    ok(execs().length === 1, "expected 1 probe exec, got " + execs().length);
    kiri.on({ type: "exec", id: "a1", cmd: execs()[0].path, code: 0, output: "\n\x1eroot\x1fweb\x1f/app" });
    input.value = "ls -la";
    form.requestSubmit();
    ok(execs().length === 2, "expected ls exec");
    ok(!execs()[1].path.includes("id -un") && !execs()[1].path.includes("hostname"), "subshells still in wrapped cmd: " + execs()[1].path);
  });

  await t("long 150-line ls streams via exec-out and keeps prompt visible inside #content", async () => {
    const longLs = Array.from({ length: 150 }, (_, i) => `drwxr-xr-x  2 root root 4096 Nov 28 21:00 entry-${String(i).padStart(3, "0")}`).join("\n");
    const cmdPath = execs()[1].path;
    kiri.on({ type: "exec-out", id: "a1", cmd: cmdPath, chunk: longLs.slice(0, 2000) + "\n\x1eroot\x1fweb\x1f/app" });
    ok(outEl.textContent.includes("entry-000") && !outEl.textContent.includes("\x1e"), "exec-out should show live output without PS1_MARK");

    kiri.on({ type: "exec", id: "a1", cmd: cmdPath, code: 0, output: `${longLs}\n\x1eroot\x1fweb\x1f/app` });
    await tick(10);
    ok(inBounds(), `prompt clipped outside #content: form=${JSON.stringify(form.getBoundingClientRect())} content=${JSON.stringify(content.getBoundingClientRect())}`);
    ok(atTermBottom(), `termEl not at bottom: scrollTop=${termEl.scrollTop} scrollHeight=${termEl.scrollHeight} clientHeight=${termEl.clientHeight}`);
  });

  await t("scrolling up in container terminal snaps back on typing, ArrowUp, and empty Enter", () => {
    termEl.scrollTop = 0;
    termEl.dispatchEvent(new Event("scroll"));
    ok(termEl.scrollTop === 0 && termEl.scrollHeight > termEl.clientHeight + 200, "did not scroll up");

    input.value = "p";
    input.dispatchEvent(new Event("input", { bubbles: true }));
    ok(atTermBottom() && inBounds(), "typing did not snap back to prompt");

    termEl.scrollTop = 0;
    termEl.dispatchEvent(new Event("scroll"));
    input.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowUp", bubbles: true, cancelable: true }));
    ok(input.value === "ls -la" && atTermBottom(), "ArrowUp did not snap back to prompt");

    termEl.scrollTop = 0;
    termEl.dispatchEvent(new Event("scroll"));
    input.value = "";
    form.requestSubmit();
    ok(atTermBottom(), "empty Enter did not snap back to prompt");
  });

  await t("manual scroll-up during streaming output is preserved until user input", () => {
    input.value = "tail -f app.log";
    form.requestSubmit();
    const tailCmd = execs().pop().path;
    kiri.on({ type: "exec-out", id: "a1", cmd: tailCmd, chunk: Array.from({ length: 80 }, (_, i) => `log line ${i}`).join("\n") + "\n" });
    termEl.scrollTop = 0;
    kiri.on({ type: "exec-out", id: "a1", cmd: tailCmd, chunk: "log line 80\n" });
    ok(termEl.scrollTop === 0, "mid-stream exec-out yanked scroll position");
    kiri.on({ type: "exec", id: "a1", cmd: tailCmd, code: 0, output: Array.from({ length: 81 }, (_, i) => `log line ${i}`).join("\n") + "\n\x1eroot\x1fweb\x1f/app" });
    ok(termEl.scrollTop === 0, "finishExec yanked scroll position");
    scrollTermToPrompt();
  });

  await t("built-in xterm drawer keeps container prompt visible, handles progressive shells, and snaps to prompt on ls", async () => {
    document.querySelector("#statusbar [data-htterm]").click();
    ok(terms("shells").length === 1, "shells not requested");
    // Fast initial host shells response opens 1 tab; second response with WSL updates list without opening a 2nd tab.
    kiri.on({ type: "term", ev: "shells", default: "/bin/zsh", shells: [{ id: "/bin/zsh", label: "zsh", group: "" }] });
    kiri.on({ type: "term", ev: "shells", default: "/bin/zsh", shells: [{ id: "/bin/zsh", label: "zsh", group: "" }, { id: "wsl:Ubuntu", label: "WSL · Ubuntu", group: "WSL" }] });
    ok(terms("open").length === 1 && ht.tabs.length === 1, "progressive shells update must keep single tab");
    await tick();

    scrollTermToPrompt();
    ok(inBounds(), "container prompt clipped when bottom terminal drawer is open");

    const pane = ht.panes.get(terms("open")[0].id);
    const xtermOut = Array.from({ length: 120 }, (_, i) => `item-${i}`).join("\r\n") + "\r\n$ ";
    kiri.on({ type: "term", ev: "data", id: pane.id, b64: b64(xtermOut) });
    for (let i = 0; i < 30 && pane.term.buffer.active.baseY <= 20; i++) await tick(10);
    ok(pane.term.buffer.active.baseY > 20, "xterm scrollback did not populate");

    pane.term.scrollToTop();
    ok(pane.term.buffer.active.viewportY === 0, "xterm did not scroll to top");

    pane.term.input("ls\r");
    ok(pane.term.buffer.active.viewportY === pane.term.buffer.active.baseY, "xterm did not snap to bottom on user input");

    const xtermLs2 = Array.from({ length: 90 }, (_, i) => `next-${i}`).join("\r\n") + "\r\n$ ";
    kiri.on({ type: "term", ev: "data", id: pane.id, b64: b64(xtermLs2) });
    for (let i = 0; i < 30; i++) {
      await tick(10);
      const b = pane.term.buffer.active;
      const tail = [b.length - 3, b.length - 2, b.length - 1].map((n) => b.getLine(Math.max(0, n))?.translateToString(true) || "").join("");
      if (tail.includes("next-89")) break;
    }
    ok(pane.term.buffer.active.viewportY === pane.term.buffer.active.baseY,
      `xterm drifted off bottom after long ls: viewportY=${pane.term.buffer.active.viewportY} baseY=${pane.term.buffer.active.baseY}`);
  });

  report(R);
})();
