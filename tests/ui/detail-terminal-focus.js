// parity: macos windows linux
const results = [];
const test = (name, fn) => { try { fn(); results.push("PASS " + name); } catch (e) { results.push("FAIL " + name + ": " + e.message); } };
const check = (ok, message) => { if (!ok) throw new Error(message); };
const decode = (b64) => new TextDecoder().decode(Uint8Array.from(atob(b64), (c) => c.charCodeAt(0)));
const cterms = (name) => sent.filter((s) => s.type === "cterm" && s.name === name);
const container = { Id: "redis", Names: ["/redis"], Image: "redis:alpine", State: "running", Ports: [] };
const lists = (containers) => kiri.on({ type: "lists", containers, images: [], volumes: [], networks: [] });

lists([container]);
show("containers");
openDetail(container.Id);
setTab("terminal");
setTimeout(() => {
  const ta = ct.term?.textarea;
  check(ta, "xterm.js textarea did not mount");
  const openCount = cterms("open").length;
  check(openCount === 1, "expected 1 cterm open, got " + openCount);
  ct.term.focus();
  let blurred = false;
  ta.addEventListener("blur", () => { blurred = true; });
  test("refreshing the list preserves terminal focus and keeps the live PTY session", () => {
    check(document.activeElement === ta, "the terminal did not receive focus before the refresh");
    lists([{ ...container, Image: "redis:8" }]);
    check(document.querySelector(".dfacts").textContent.includes("redis:8"), "the details above the terminal did not refresh");
    check(document.activeElement === ta, "the list refresh dropped terminal focus");
    check(!blurred, "the terminal blurred during the refresh");
    check(cterms("open").length === openCount, "the list refresh reopened the cterm session");
  });
  test("a list refresh leaves focus outside the Terminal where it was", () => {
    const search = document.getElementById("gq");
    search.focus();
    lists([container]);
    check(document.activeElement === search, "the terminal stole focus");
  });
  test("Tab, Shift+Tab, and Ctrl+C stay in the terminal and forward to the PTY", () => {
    ct.term.focus();
    const before = cterms("input").length;
    const tab = new KeyboardEvent("keydown", { key: "Tab", code: "Tab", keyCode: 9, bubbles: true, cancelable: true });
    ta.dispatchEvent(tab);
    check(document.activeElement === ta, "Tab moved focus out of the terminal");
    check(cterms("input").length > before && decode(cterms("input").at(-1).value) === "\t", "Tab did not forward \\t to PTY");
    const shiftTab = new KeyboardEvent("keydown", { key: "Tab", code: "Tab", keyCode: 9, shiftKey: true, bubbles: true, cancelable: true });
    ta.dispatchEvent(shiftTab);
    check(document.activeElement === ta, "Shift+Tab moved focus out of the terminal");
    const beforeInt = cterms("input").length;
    ta.dispatchEvent(new KeyboardEvent("keydown", { key: "c", code: "KeyC", keyCode: 67, ctrlKey: true, bubbles: true, cancelable: true }));
    check(cterms("input").length > beforeInt && decode(cterms("input").at(-1).value) === "\x03", "Ctrl+C did not forward SIGINT (\\x03) to PTY");
    // Ctrl+K / Ctrl+F on Windows (and Cmd+K on macOS) inside xterm must never steal focus to global search #gq.
    ta.dispatchEvent(new KeyboardEvent("keydown", { key: "k", code: "KeyK", keyCode: 75, ctrlKey: WIN, metaKey: !WIN && !LINUX, bubbles: true, cancelable: true }));
    check(document.activeElement === ta, "Ctrl/Cmd+K stole focus from terminal to search");
    if (WIN) {
      ta.dispatchEvent(new KeyboardEvent("keydown", { key: "f", code: "KeyF", keyCode: 70, ctrlKey: true, bubbles: true, cancelable: true }));
      check(document.activeElement === ta, "Ctrl+F on Windows stole focus from terminal to search");
    }
  });
  test("a stopped container closes the PTY session and removes the active terminal", () => {
    ct.term.focus();
    const sid = ct.sid;
    lists([{ ...container, State: "exited" }]);
    check(!termEl.isConnected && !ct.sid && /Start the container/.test(document.getElementById("dbody").textContent), "the terminal is still active");
    check(cterms("close").some((s) => s.id === sid), "stopping container did not close the cterm session");
  });
  report(results);
}, 30);
