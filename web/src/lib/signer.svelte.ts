// SPDX-License-Identifier: AGPL-3.0-or-later
// This browser as a device of a work: its key, whose it is in the work, and signing with it on top of the work's log.
import { api } from "./api";
import type { components } from "./api-types";
import * as sdk from "./sdk";
import { session } from "./session.svelte";

type Work = components["schemas"]["WorkView"];

export class Signer {
  /** The work's log and keys. */
  work = $state<Work | null>(null);
  seed = $state<string | null>(sdk.seed());
  key = $state<sdk.Key | null>(null);
  error = $state("");
  /** Whose key of the work this browser holds, if any. */
  holder = $derived(
    this.key && this.work
      ? (this.work.keys.find((k) => k.key === this.key!.key && !k.revoked)?.handle ?? null)
      : null,
  );
  /** Whether this browser signs for the caller: its key is theirs (on an open server, anyone's). */
  signs = $derived(
    this.holder !== null && this.holder !== "work" && (!session.accounts || this.holder === session.user?.handle),
  );
  /** The command that makes this browser's key a key of the work. */
  addKey = $derived(
    this.key
      ? `plektaro log pull\nplektaro sign '${JSON.stringify({ kind: "key_added", handle: session.user?.handle ?? "<handle>", device: "browser", public: this.key.public })}'\ngit push origin refs/plektaro/log`
      : "",
  );

  constructor(
    private owner: string,
    private name: string,
  ) {}

  /** The work's log as it is now: signing continues on top of it. */
  load = async () => {
    const params = { path: { owner: this.owner, name: this.name } };
    this.work = (await api.GET("/api/v1/repos/{owner}/{name}/work", { params })).data ?? null;
    if (this.seed && !this.key) {
      try {
        this.key = await sdk.key(this.seed);
      } catch (problem) {
        this.error = `This browser's key: ${problem}`;
      }
    }
  };

  make = async () => {
    this.seed = sdk.makeSeed();
    this.key = null;
    await this.load();
  };

  forget = () => {
    sdk.forgetSeed();
    this.seed = null;
    this.key = null;
  };

  /**
   * `payload` signed with this browser's key, on top of the log as it is now: the record to send. `check` sees that log
   * first and throws if the payload would not say what the person was shown.
   */
  async sign(payload: Record<string, unknown>, check?: (records: string[]) => Promise<void>): Promise<string> {
    await this.load();
    if (!this.seed || !this.work) throw new Error("no key or no work");
    await check?.(this.work.records);
    return (await sdk.sign(this.seed, this.work.records, payload)).record;
  }
}
