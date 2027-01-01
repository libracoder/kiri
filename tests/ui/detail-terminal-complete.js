// parity: macos windows linux
// Interactive container terminal: native PTY keys (Tab, arrows, Escape),
// multi-line paste confirmation, shell exit, and reconnect.
const results = [];
const test = (name, fn) => { try { fn(); results.push("PASS " + name); } catch (e) { results.push("FAIL " + name + ": " + e.message); } };
const check = (ok, message) => { if (!ok) throw new Error(message); };
const decode = (b64) => new TextDecoder().decode(Uint8Array.from(atob(b64), (c) => c.charCodeAt(0)));
const cterms = (name) => sent.filter((s) => s.type === "cterm" && s.name === name);
const container = { Id: "redis", Names: ["/redis"], Image: "redis:alpine", State: "running", Ports: [] };
kiri.on({ type: "lists", containers: [container], images: [], volumes: [], networks: [] });
show("containers");
openDetail(container.Id);
setTab("terminal");
setTimeout(() => {
  const ta = ct.term?.textarea;
  check(ta, "xterm textarea not mounted");
  ct.term.focus();

  test("Tab, arrows, and Escape go straight to the PTY for native shell completion and editors", () => {
    const sendKey = (opts) => {
      const before = cterms("input").length;
      ta.dispatchEvent(new KeyboardEvent("keydown", { bubbles: true, cancelable: true, ...opts }));
      check(cterms("input").length > before, `key ${opts.key} sent no input`);
      return decode(cterms("input").at(-1).value);
    };
    check(sendKey({ key: "Tab", code: "Tab", keyCode: 9 }) === "\t", "Tab did not send \\t");
    check(sendKey({ key: "ArrowUp", code: "ArrowUp", keyCode: 38 }) === "\x1b[A", "ArrowUp did not send CSI A");
    check(sendKey({ key: "ArrowDown", code: "ArrowDown", keyCode: 40 }) === "\x1b[B", "ArrowDown did not send CSI B");
    check(sendKey({ key: "Escape", code: "Escape", keyCode: 27 }) === "\x1b", "Escape did not send ESC");
    check(ui.detail?.id === container.Id, "Escape closed the detail view");
  });

  test("single-line paste sends straight to PTY; multi-line paste (LF or CR) asks first and Cancel+Enter cancels", () => {
    const sid = ct.sid;
    const before1 = cterms("input").length;
    kiri.on({ type: "term", ev: "paste", id: `ct:${sid}`, text: "sudo apt install -y nodejs" });
    check(!termEl.querySelector(".htask") && cterms("input").length === before1 + 1, "single-line paste failed");
    check(decode(cterms("input").at(-1).value) === "sudo apt install -y nodejs", "single-line paste text mismatch");

    // Stale paste targeting an old session must be ignored.
    const beforeStale = cterms("input").length;
    kiri.on({ type: "term", ev: "paste", id: "ct:stale999", text: "rm -rf /" });
    check(cterms("input").length === beforeStale && !termEl.querySelector(".htask"), "stale session paste was not ignored");

    // Bare CR separator triggers multi-line confirmation, and pressing Enter on Cancel must not paste.
    const beforeCr = cterms("input").length;
    kiri.on({ type: "term", ev: "paste", id: `ct:${sid}`, text: "echo one\recho two" });
    const askCr = termEl.querySelector(".htask");
    check(askCr && /Paste 2 lines/.test(askCr.textContent), "CR-only multi-line paste did not prompt");
    const cancelBtn = askCr.querySelector('[data-htask="no"]');
    cancelBtn.focus();
    cancelBtn.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }));
    check(cterms("input").length === beforeCr, "Enter on focused Cancel button pasted commands");
    cancelBtn.click();
    check(!termEl.querySelector(".htask") && cterms("input").length === beforeCr, "Cancel button did not close dialog");

    const before2 = cterms("input").length;
    kiri.on({ type: "term", ev: "paste", id: `ct:${sid}`, text: "echo one\necho two\n" });
    const ask = termEl.querySelector(".htask");
    check(ask && /Paste 2 lines/.test(ask.textContent), "multi-line paste did not prompt");
    check(cterms("input").length === before2, "multi-line paste sent before confirmation");
    ask.querySelector('[data-htask="yes"]').click();
    check(cterms("input").length === before2 + 1 && decode(cterms("input").at(-1).value).includes("echo one\recho two"), "confirmed paste not delivered");
  });

  test("shell exit handles null exit code and offers Reconnect which opens a fresh cterm session", () => {
    const oldSid = ct.sid;
    const opensBefore = cterms("open").length;
    kiri.on({ type: "cterm", ev: "exit", id: oldSid, code: null });
    check(ct.exited, "ct.exited not set");
    const btn = termEl.querySelector("[data-ctreconnect]");
    check(btn, "Reconnect button missing after shell exit");
    btn.click();
    check(cterms("open").length === opensBefore + 1 && ct.sid !== oldSid && !ct.exited, "Reconnect did not open a new session");
  });

  report(results);
}, 30);
