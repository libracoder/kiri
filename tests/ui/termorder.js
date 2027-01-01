// Interactive container terminal: mid-stream user responses (e.g. apt [Y/n] or Ctrl+C)
// flow over the same live PTY session, and late events from closed sessions are ignored (#338).
kiri.on({ type: "status", version: "0.2.2", app: "Kiri", ours: "kiri", context: "kiri" });
const R = [];
const t = (name, fn) => { try { fn(); R.push("PASS " + name); } catch (e) { R.push("FAIL " + name + ": " + e.message); } };
const eq = (a, b, m) => { if (JSON.stringify(a) !== JSON.stringify(b)) throw new Error(m + ": got " + JSON.stringify(a) + " want " + JSON.stringify(b)); };
const b64 = (s) => btoa(String.fromCharCode(...new TextEncoder().encode(s)));
const decode = (s) => new TextDecoder().decode(Uint8Array.from(atob(s), (c) => c.charCodeAt(0)));
const cterms = (name) => sent.filter((s) => s.type === "cterm" && s.name === name);

show("containers"); openDetail("a1"); setTab("terminal"); render();

t("typing an interactive response while a command runs sends stdin to the live PTY session", () => {
  const sid = ct.sid;
  eq(cterms("open").length, 1, "one cterm open");
  kiri.on({ type: "cterm", ev: "data", id: sid, b64: b64("Do you want to continue? [Y/n] ") });
  ct.term.input("y\r");
  const lastIn = cterms("input").at(-1);
  eq(lastIn.id, sid, "stdin targeted active session");
  eq(decode(lastIn.value), "y\r", "interactive confirmation sent");
  ct.term.input("\x03");
  eq(decode(cterms("input").at(-1).value), "\x03", "Ctrl+C interrupt sent");
});

t("late events from a closed or reconnected session are ignored", () => {
  const oldSid = ct.sid;
  kiri.on({ type: "cterm", ev: "exit", id: oldSid, code: 130 });
  termEl.querySelector("[data-ctreconnect]").click();
  const newSid = ct.sid;
  eq(newSid !== oldSid, true, "new session opened");
  // Late exit from the superseded session must not mark the new session exited.
  kiri.on({ type: "cterm", ev: "exit", id: oldSid, code: 1 });
  eq(ct.exited, false, "stale exit corrupted active session");
  eq(!!termEl.querySelector(".ct-exit"), false, "stale exit showed reconnect banner");
});

report(R);
