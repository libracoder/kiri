import * as readline from "node:readline";

export class RefusedError extends Error {
  constructor(reason) {
    super(`refused by Kiri: ${reason}`);
    this.name = "RefusedError";
    this.reason = reason;
  }
}

export class Host {
  #iter;
  #out;
  #seq = 0;
  #queued = [];
  #pending = new Map();
  #reading = null;
  #closed = false;

  constructor(input = process.stdin, output = process.stdout) {
    const rl = readline.createInterface({ input, crlfDelay: Infinity });
    this.#iter = rl[Symbol.asyncIterator]();
    this.#out = output;
  }

  _send(obj) {
    this.#out.write(JSON.stringify(obj) + "\n");
  }

  _shiftQueued() {
    return this.#queued.shift();
  }

  get _closed() {
    return this.#closed;
  }

  // Reads and routes one line. Concurrent callers share the one read, so no
  // reply is taken by a call it was not for.
  _read() {
    this.#reading ??= this.#iter.next().then((next) => {
      this.#reading = null;
      if (next.done) {
        this.#closed = true;
        return;
      }
      let msg;
      try { msg = JSON.parse(next.value); } catch { return; }
      const waiting = this.#pending.get(msg?.call);
      if (waiting) {
        this.#pending.delete(msg.call);
        waiting(msg);
      } else if (typeof msg?.job === "string") {
        this.#queued.push(msg);
      }
    });
    return this.#reading;
  }

  async call(op, args = {}) {
    const id = `c${++this.#seq}`;
    let reply;
    this.#pending.set(id, (msg) => { reply = msg; });
    this._send({ call: id, op, args });
    while (!reply) {
      if (this.#closed) throw new Error("Kiri daemon closed stdin");
      await this._read();
    }
    if (typeof reply.refused === "string") throw new RefusedError(reply.refused);
    if (typeof reply.error === "string") throw new Error(reply.error);
    return reply.result ?? null;
  }

  setStatus(text, tone = "neutral", lines = [], buttons = []) {
    return this.call("status.set", { text, tone, lines, buttons });
  }
  clearStatus() { return this.call("status.set", null); }
  setCounts(counts) { return this.call("counts.set", counts); }
  notify(text, tone = "neutral", button = null) { return this.call("notify", { text, tone, button }); }
  refresh(place, id = "") { return this.call("refresh", { place, id }); }
  containersList() { return this.call("containers.list", {}); }
  containersAct(id, action) { return this.call("containers.act", { id, action }); }
  containerHttp(id, port, method = "GET", path = "/", headers = {}, body = "") {
    return this.call("container.http", { id, port, method, path, headers, body });
  }
  imagesList() { return this.call("images.list", {}); }
  volumesList() { return this.call("volumes.list", {}); }
  networksList() { return this.call("networks.list", {}); }
  httpFetch(method, url, headers = {}, body = "") {
    return this.call("http.fetch", { method, url, headers, body });
  }
  storeGet(key) { return this.call("store.get", { key }); }
  storeSet(key, value) { return this.call("store.set", { key, value }); }
  settingsGet() { return this.call("settings.get", {}); }
  log(text) { return this.call("log", { text }); }
}

export async function run(handler, { input = process.stdin, output = process.stdout } = {}) {
  const host = new Host(input, output);
  const dispatch = async (job) => {
    if (job.kind === "hello") {
      host._send({ job: job.job, result: {} });
      return;
    }
    try {
      const result = (await handler(job, host)) ?? {};
      host._send({ job: job.job, result });
    } catch (err) {
      host._send({ job: job.job, error: err instanceof Error ? err.message : String(err) });
    }
  };
  while (true) {
    let queued;
    while ((queued = host._shiftQueued())) await dispatch(queued);
    if (host._closed) break;
    await host._read();
  }
}

export const block = {
  h: (h, sub = "") => ({ h, sub }),
  text: (text) => ({ text }),
  tiles: (tiles) => ({ tiles }),
  table: (cols, rows, empty = "Nothing here.") => ({ table: { cols, rows, empty } }),
  buttons: (buttons) => ({ buttons }),
};

export const action = {
  modal: (title, sub, blocks) => ({ modal: { title, sub, blocks } }),
  toast: (text, tone = "neutral", refresh = false) => ({ toast: { text, tone }, refresh }),
};

export const verdict = {
  allow: () => ({ answer: "allow" }),
  warn: (reason) => ({ answer: "warn", reason }),
  block: (reason) => ({ answer: "block", reason }),
};
