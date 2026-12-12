// Kiri's sandbox bridge for Cloudflare: one Durable Object and container per
// sandbox, behind the HTTP every bridge speaks (see src/providers/bridge.rs).

import { Files, SandboxFileError } from "@cloudflare/sandbox";
import { DurableObject } from "cloudflare:workers";
import { Buffer } from "node:buffer";

interface Env {
  SANDBOX: DurableObjectNamespace<KiriSandbox>;
  KIRI_BRIDGE_TOKEN: string;
}

const TTL_MS = 5 * 60 * 1000;

export class KiriSandbox extends DurableObject<Env> {
  private get container() {
    const c = this.ctx.container;
    if (!c) throw new Error("the container binding is not configured");
    return c;
  }

  // Storage marks a sandbox as created; without it the sandbox is gone.
  private async live() {
    return (await this.ctx.storage.get<number>("ttl")) !== undefined;
  }

  private async ensure() {
    const ttl = (await this.ctx.storage.get<number>("ttl")) ?? TTL_MS;
    if (!this.container.running) {
      this.container.start({ image: this.container.images.sandbox, enableInternet: true });
    }
    await this.container.setInactivityTimeout(ttl);
  }

  async create(ttl: number) {
    await this.ctx.storage.put("ttl", ttl);
    await this.ensure();
  }

  async state() {
    if (!(await this.live())) return "gone";
    return this.container.running ? "running" : "stopped";
  }

  async destroy() {
    if (this.container.running) await this.container.destroy("destroyed by kiri");
    await this.ctx.storage.deleteAll();
  }

  async exec(cmd: string[], env: Record<string, string>, cwd: string | undefined, timeoutSecs: number | undefined) {
    if (!(await this.live())) return null;
    await this.ensure();
    const signal = timeoutSecs ? AbortSignal.timeout(timeoutSecs * 1000) : undefined;
    const p = await this.container.exec(cmd, { cwd, env: Object.keys(env).length ? env : undefined, stderr: "pipe", signal });
    const out = await p.output();
    return {
      exit_code: out.exitCode,
      stdout: Buffer.from(out.stdout).toString("base64"),
      stderr: Buffer.from(out.stderr).toString("base64"),
    };
  }

  async readFile(path: string): Promise<Uint8Array | null> {
    if (!(await this.live())) return null;
    await this.ensure();
    try {
      return new Uint8Array(await (await new Files(this.container).readFile(path)).arrayBuffer());
    } catch (e) {
      if (SandboxFileError.is(e) && e.code === "ENOENT") return null;
      throw e;
    }
  }

  async writeFile(path: string, data: Uint8Array) {
    if (!(await this.live())) return false;
    await this.ensure();
    await new Files(this.container).writeFile(path, data);
    return true;
  }
}

function authorized(request: Request, env: Env) {
  const got = new TextEncoder().encode(request.headers.get("Authorization") ?? "");
  const want = new TextEncoder().encode(`Bearer ${env.KIRI_BRIDGE_TOKEN}`);
  return env.KIRI_BRIDGE_TOKEN && got.byteLength === want.byteLength && crypto.subtle.timingSafeEqual(got, want);
}

const missing = () => Response.json({ message: "no such sandbox" }, { status: 404 });

export default {
  async fetch(request, env) {
    if (!authorized(request, env)) return Response.json({ message: "unauthorized" }, { status: 401 });
    const url = new URL(request.url);
    const [, root, id, action] = url.pathname.split("/");
    if (root !== "sandboxes") return missing();

    if (!id && request.method === "POST") {
      const body = await request.json<{ timeout_secs?: number }>();
      const name = `sbx-${crypto.randomUUID()}`;
      await env.SANDBOX.getByName(name).create((body.timeout_secs ?? TTL_MS / 1000) * 1000);
      return Response.json({ id: name });
    }
    if (!id) return missing();
    const sb = env.SANDBOX.getByName(decodeURIComponent(id));

    if (!action && request.method === "GET") return Response.json({ state: await sb.state() });
    if (!action && request.method === "DELETE") {
      await sb.destroy();
      return new Response(null, { status: 204 });
    }
    if (action === "exec" && request.method === "POST") {
      const b = await request.json<{ cmd: string[]; env?: Record<string, string>; cwd?: string; timeout_secs?: number }>();
      const r = await sb.exec(b.cmd, b.env ?? {}, b.cwd ?? undefined, b.timeout_secs ?? undefined);
      return r ? Response.json(r) : missing();
    }
    const path = url.searchParams.get("path");
    if (action === "file" && path && request.method === "GET") {
      const data = await sb.readFile(path);
      return data ? new Response(data, { headers: { "Content-Type": "application/octet-stream" } }) : missing();
    }
    if (action === "file" && path && request.method === "PUT") {
      const ok = await sb.writeFile(path, new Uint8Array(await request.arrayBuffer()));
      return ok ? new Response(null, { status: 204 }) : missing();
    }
    return Response.json({ message: "not found" }, { status: 404 });
  },
} satisfies ExportedHandler<Env>;
