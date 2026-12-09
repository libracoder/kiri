import type { Readable, Writable } from "node:stream";

export interface Job {
  job: string;
  kind: string;
  page?: string;
  tab?: string;
  fact?: string;
  column?: string;
  list?: string;
  action?: string;
  name?: string;
  hook?: string;
  ref?: string;
  event?: string;
  target?: unknown;
  rows?: unknown[];
  values?: Record<string, unknown>;
  args?: string[];
  settings?: Record<string, unknown>;
  data?: unknown;
  lang?: string;
}

export class RefusedError extends Error {
  readonly reason: string;
  constructor(reason: string);
}

export class Host {
  constructor(input?: Readable, output?: Writable);
  call(op: string, args?: unknown): Promise<unknown>;
  setStatus(text: string, tone?: string, lines?: unknown[], buttons?: unknown[]): Promise<unknown>;
  clearStatus(): Promise<unknown>;
  setCounts(counts: Record<string, number>): Promise<unknown>;
  notify(text: string, tone?: string, button?: unknown): Promise<unknown>;
  refresh(place: string, id?: string): Promise<unknown>;
  containersList(): Promise<unknown>;
  containersAct(id: string, action: "start" | "stop" | "restart"): Promise<unknown>;
  containerHttp(id: string, port: number, method?: string, path?: string, headers?: Record<string, string>, body?: string): Promise<unknown>;
  imagesList(): Promise<unknown>;
  volumesList(): Promise<unknown>;
  networksList(): Promise<unknown>;
  httpFetch(method: string, url: string, headers?: Record<string, string>, body?: string): Promise<unknown>;
  storeGet(key: string): Promise<unknown>;
  storeSet(key: string, value: unknown): Promise<unknown>;
  settingsGet(): Promise<unknown>;
  log(text: string): Promise<unknown>;
}

export type Handler = (job: Job, host: Host) => Promise<Record<string, unknown> | void> | Record<string, unknown> | void;

export function run(handler: Handler, io?: { input?: Readable; output?: Writable }): Promise<void>;

export const block: {
  h(title: string, sub?: string): Record<string, unknown>;
  text(body: string): Record<string, unknown>;
  tiles(tiles: Array<{ k: string; v: string; sub?: string; tone?: string }>): Record<string, unknown>;
  table(cols: string[], rows: unknown[][], empty?: string): Record<string, unknown>;
  buttons(buttons: Record<string, unknown>[]): Record<string, unknown>;
};

export const action: {
  modal(title: string, sub: string, blocks: Record<string, unknown>[]): Record<string, unknown>;
  toast(text: string, tone?: string, refresh?: boolean): Record<string, unknown>;
};

export const verdict: {
  allow(): { answer: "allow" };
  warn(reason: string): { answer: "warn"; reason: string };
  block(reason: string): { answer: "block"; reason: string };
};
