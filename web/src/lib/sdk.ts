// SPDX-License-Identifier: AGPL-3.0-or-later
// plektaro-core as WebAssembly (crates/plektaro-wasm, built by `pnpm wasm`): this browser's key and what it signs. The key's
// seed stays in this browser's storage for this server and is never sent; only signed records leave it.
//
// The module's interface: JSON in, JSON out through its memory – plk_alloc for a request, a call, an answer of four
// bytes of length, a byte 1 (success) or 0 (error) and the text, given back with plk_free. Its randomness comes from
// crypto.getRandomValues through its import env.random_fill.
import url from "./plektaro.wasm?url";

interface Module {
  memory: WebAssembly.Memory;
  plk_alloc(len: number): number;
  plk_free(ptr: number, len: number): void;
  plk_device(ptr: number, len: number): number;
  plk_sign(ptr: number, len: number): number;
  plk_deployment(ptr: number, len: number): number;
}

let loading: Promise<Module> | null = null;

function load(): Promise<Module> {
  loading ??= (async () => {
    const bytes = await (await fetch(url)).arrayBuffer();
    let memory: WebAssembly.Memory | null = null;
    const env = {
      random_fill(ptr: number, len: number) {
        // getRandomValues fills at most 65536 bytes at a time.
        for (let at = 0; at < len; at += 65536) {
          crypto.getRandomValues(new Uint8Array(memory!.buffer, ptr + at, Math.min(65536, len - at)));
        }
      },
    };
    const { instance } = await WebAssembly.instantiate(bytes, { env });
    const module = instance.exports as unknown as Module;
    memory = module.memory;
    return module;
  })();
  return loading;
}

async function call<T>(name: "plk_device" | "plk_sign" | "plk_deployment", request: unknown): Promise<T> {
  const module = await load();
  const input = new TextEncoder().encode(JSON.stringify(request));
  const ptr = module.plk_alloc(input.length);
  new Uint8Array(module.memory.buffer, ptr, input.length).set(input);
  const answer = module[name](ptr, input.length);
  const view = new DataView(module.memory.buffer, answer, 5);
  const len = view.getUint32(0, true);
  const ok = view.getUint8(4) === 1;
  const text = new TextDecoder().decode(new Uint8Array(module.memory.buffer, answer + 5, len));
  module.plk_free(answer, len + 5);
  if (!ok) throw new Error(text);
  return JSON.parse(text) as T;
}

/** A device's key: what `key_added` carries, and its id. */
export interface Key {
  public: string;
  key: string;
}

/** A signed record: the event's id and the record as the log keeps it. */
export interface Signed {
  id: string;
  record: string;
}

const STORE = "plektaro.device";

/** This browser's seed, if it has made a key. */
export function seed(): string | null {
  return localStorage.getItem(STORE);
}

/** Makes a key for this browser and keeps its seed here. */
export function makeSeed(): string {
  const bytes = crypto.getRandomValues(new Uint8Array(32));
  const hex = Array.from(bytes, (b) => b.toString(16).padStart(2, "0")).join("");
  localStorage.setItem(STORE, hex);
  return hex;
}

/** Forgets this browser's key: what it signed stays valid until the work revokes it. */
export function forgetSeed() {
  localStorage.removeItem(STORE);
}

/** The key of a seed. */
export function key(seed: string): Promise<Key> {
  return call<Key>("plk_device", { seed });
}

/** Signs `payload` (one of RFC 0001's kinds, with `kind`) on top of the log's `records`. */
export function sign(seed: string, records: string[], payload: Record<string, unknown>): Promise<Signed> {
  return call<Signed>("plk_sign", { seed, records, now: Date.now(), payload });
}

/** What a deployment is for, as its signed record in the log says. */
export interface Deployment {
  environment: string;
  commit: string;
  requester: string;
  /** The files it is handed. */
  results: { job: string; name: string; sha256: string }[];
}

/** The deployment `request` (its event's id) in the log's `records`, read and checked here rather than by the server. */
export function deployment(records: string[], request: string): Promise<Deployment> {
  return call<Deployment>("plk_deployment", { records, request });
}
