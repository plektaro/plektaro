<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
<script lang="ts">
  import { api } from "../lib/api";
  import type { components } from "../lib/api-types";
  import { ago, short, when } from "../lib/format";
  import { href, route } from "../lib/router.svelte";
  import * as sdk from "../lib/sdk";
  import { mayChange, session } from "../lib/session.svelte";
  import Diff from "./Diff.svelte";

  type Detail = components["schemas"]["PullDetailView"];
  type DiffView = components["schemas"]["DiffView"];
  type Verdict = components["schemas"]["VerdictView"];
  type Method = components["schemas"]["MethodView"];
  type Side = components["schemas"]["SideView"];
  type Work = components["schemas"]["WorkView"];

  let { owner, name, number }: { owner: string; name: string; number: number } = $props();

  let detail = $state<Detail | null>(null);
  let diff = $state<DiffView | null>(null);
  let error = $state("");
  let comment = $state("");
  let verdict = $state<Verdict>("comment");
  let review = $state("");
  let method = $state<Method>("merge");
  let busy = $state(false);
  /** The work's log and keys; this browser's seed and key; whether a review is to be signed. */
  let work = $state<Work | null>(null);
  let seed = $state<string | null>(sdk.seed());
  let key = $state<sdk.Key | null>(null);
  let signing = $state(true);

  const tab = $derived(route.query.get("tab") ?? "conversation");
  /** The pull request's address in the API. */
  function at() {
    return { params: { path: { owner, name, number } } };
  }
  const pull = $derived(detail?.pull);
  const head = $derived(detail?.compare?.head_commit ?? null);
  const me = $derived(session.user?.handle ?? null);
  const mine = $derived(!!me && pull?.author === me);
  const writer = $derived(detail?.permission === "write" || detail?.permission === "admin");
  /** Whose key of the work this browser holds, if any. */
  const holder = $derived(key && work ? (work.keys.find((k) => k.key === key!.key && !k.revoked)?.handle ?? null) : null);
  /** Whether this browser signs for the caller: its key is theirs (on an open server, anyone's). */
  const signs = $derived(holder !== null && holder !== "work" && (!session.accounts || holder === me));
  /** The command that makes this browser's key a key of the work. */
  const addKey = $derived(
    key
      ? `plektaro log pull\nplektaro sign '${JSON.stringify({ kind: "key_added", handle: me ?? "<handle>", device: "browser", public: key.public })}'\ngit push origin refs/plektaro/log`
      : "",
  );
  /** The verdicts that stand: the latest of each person, on the head as it is now. */
  const standing = $derived.by(() => {
    const latest = new Map<string, Verdict>();
    for (const r of detail?.reviews ?? [])
      if (r.commit === head && r.verdict !== "comment") latest.set(r.author ?? "someone", r.verdict);
    return latest;
  });
  const approvals = $derived([...standing.values()].filter((v) => v === "approve").length);
  const changes = $derived([...standing.values()].filter((v) => v === "changes").length);
  /** Everything said, oldest first: comments on the pull request, on lines of earlier commits, and reviews. */
  const timeline = $derived.by(() => {
    const said: { at: number; key: string; who: string; text: string; what: string; outdated: boolean }[] = [];
    for (const c of detail?.comments ?? []) {
      if (c.path && c.commit === head) continue;
      const what = c.path ? `on ${c.path}:${c.line}` : "commented";
      said.push({ at: c.created, key: `c${c.id}`, who: c.author ?? "someone", text: c.body, what, outdated: !!c.path });
    }
    for (const r of detail?.reviews ?? []) {
      const what = { approve: "approved", changes: "asked for changes", comment: "reviewed" }[r.verdict];
      const outdated = r.commit !== head;
      const by = r.signer ? `, signed by ${r.signer}` : "";
      said.push({ at: r.created, key: `r${r.id}`, who: r.author ?? r.signer ?? "someone", text: r.body, what: `${what} ${short(r.commit)}${by}`, outdated });
    }
    return said.sort((a, b) => a.at - b.at);
  });

  async function load() {
    const { data, error: problem } = await api.GET("/api/v1/repos/{owner}/{name}/pulls/{number}", at());
    detail = data ?? null;
    error = problem?.error ?? "";
  }

  /** The work's log as it is now: signing continues on top of it. */
  async function loadWork() {
    const { data } = await api.GET("/api/v1/repos/{owner}/{name}/work", { params: { path: { owner, name } } });
    work = data ?? null;
    if (seed && !key) {
      try {
        key = await sdk.key(seed);
      } catch (problem) {
        error = `This browser's key: ${problem}`;
      }
    }
  }

  async function makeKey() {
    seed = sdk.makeSeed();
    key = null;
    await loadWork();
  }

  function forgetKey() {
    sdk.forgetSeed();
    seed = null;
    key = null;
  }

  /** `payload` signed with this browser's key, on top of the log as it is now. */
  async function signed(payload: Record<string, unknown>): Promise<string> {
    await loadWork();
    if (!seed || !work) throw new Error("no key or no work");
    return (await sdk.sign(seed, work.records, payload)).record;
  }

  async function propose() {
    if (!pull || !head) return;
    busy = true;
    try {
      const payload = { kind: "proposal", title: pull.title, from: `refs/heads/${pull.head}`, into: `refs/heads/${pull.base}`, head: `git:${head}` };
      const record = await signed(payload);
      const { error: problem } = await api.POST("/api/v1/repos/{owner}/{name}/pulls/{number}/proposal", { ...at(), body: { record } });
      error = problem?.error ?? "";
    } catch (problem) {
      error = String(problem);
    }
    busy = false;
    await load();
  }

  async function loadDiff() {
    const { data, error: problem } = await api.GET("/api/v1/repos/{owner}/{name}/pulls/{number}/diff", at());
    diff = data ?? null;
    if (problem) error = problem.error;
  }

  async function say(event: SubmitEvent) {
    event.preventDefault();
    const { error: problem } = await api.POST("/api/v1/repos/{owner}/{name}/pulls/{number}/comments", {
      ...at(),
      body: { body: comment },
    });
    error = problem?.error ?? "";
    if (!problem) comment = "";
    await load();
  }

  async function onLine(file: string, line: number, side: Side, body: string) {
    if (!head) return false;
    const { error: problem } = await api.POST("/api/v1/repos/{owner}/{name}/pulls/{number}/comments", {
      ...at(),
      body: { body, path: file, line, side, commit: head },
    });
    error = problem?.error ?? "";
    await load();
    return !problem;
  }

  async function judge(event: SubmitEvent) {
    event.preventDefault();
    let record: string | null = null;
    if (signs && signing && pull?.proposal && head) {
      const text = review.trim();
      const payload = { kind: "review", proposal: pull.proposal, head: `git:${head}`, verdict, ...(text ? { text } : {}) };
      try {
        record = await signed(payload);
      } catch (problem) {
        error = String(problem);
        return;
      }
    }
    const { error: problem } = await api.POST("/api/v1/repos/{owner}/{name}/pulls/{number}/reviews", {
      ...at(),
      body: { verdict, body: review, record },
    });
    error = problem?.error ?? "";
    if (!problem) review = "";
    await load();
  }

  async function merge() {
    busy = true;
    const { error: problem } = await api.POST("/api/v1/repos/{owner}/{name}/pulls/{number}/merge", {
      ...at(),
      body: { method },
    });
    busy = false;
    error = problem?.error ?? "";
    await load();
  }

  async function setState(state: "open" | "closed") {
    const { error: problem } = await api.PATCH("/api/v1/repos/{owner}/{name}/pulls/{number}", { ...at(), body: { state } });
    error = problem?.error ?? "";
    await load();
  }

  $effect(() => {
    if (tab === "files" && detail && diff === null) loadDiff();
  });

  load();
  if (mayChange()) loadWork();
</script>

{#if detail === null}
  {#if error}<p class="error">{error}</p>{:else}<p class="muted">Loading…</p>{/if}
{:else if pull}
  <h2>{pull.title} <span class="muted">#{pull.number}</span></h2>
  <p class="row">
    <span class={`badge state-${pull.state}`}>{pull.state}</span>
    <span class="muted">
      {pull.author ?? "someone"} asks to bring <span class="mono">{pull.head}</span> into
      <span class="mono">{pull.base}</span> · <span title={when(pull.created)}>{ago(pull.created)}</span>
    </span>
  </p>

  <nav class="tabs">
    <a href={href([owner, name, "pull", String(number)])} class:active={tab === "conversation"}>Conversation</a>
    <a href={href([owner, name, "pull", String(number)], { tab: "commits" })} class:active={tab === "commits"}
      >Commits {detail.compare?.total ?? ""}</a
    >
    <a href={href([owner, name, "pull", String(number)], { tab: "files" })} class:active={tab === "files"}>Files</a>
  </nav>
  {#if error}<p class="error">{error}</p>{/if}

  {#if tab === "commits"}
    {#if detail.compare}
      <ul class="list commits">
        {#each detail.compare.commits as commit (commit.id)}
          <li>
            <span><a href={href([owner, name, "commit", commit.id])}>{commit.summary}</a>
              <span class="muted">{commit.author.name} · {ago(commit.committer.time)}</span></span>
            <span class="mono">{short(commit.id)}</span>
          </li>
        {/each}
      </ul>
    {:else}
      <p class="muted">Its branches are gone.</p>
    {/if}
  {:else if tab === "files"}
    {#if diff}
      <Diff
        {diff}
        comments={detail.comments}
        commit={head}
        oncomment={mayChange() && pull.state === "open" ? onLine : null}
      />
    {:else}
      <p class="muted">Loading…</p>
    {/if}
  {:else}
    {#if pull.body}<section class="panel"><pre class="message">{pull.body}</pre></section>{/if}

    {#each timeline as entry (entry.key)}
      <div class="panel" class:outdated={entry.outdated}>
        <strong>{entry.who}</strong>
        <span class="muted">{entry.what}{entry.outdated ? " (an earlier commit)" : ""} · {ago(entry.at)}</span>
        {#if entry.text}<p class="said">{entry.text}</p>{/if}
      </div>
    {/each}

    {#if pull.state === "open"}
      <section class="panel">
        {#if !detail.compare}
          <p class="deleted">The branch {pull.head} or {pull.base} is gone.</p>
        {:else if detail.compare.total === 0}
          <p class="muted">{pull.head} has nothing that {pull.base} lacks.</p>
        {:else if detail.compare.mergeable && !detail.compare.mergeable.clean}
          <p class="deleted">Conflicts in {detail.compare.mergeable.conflicts.join(", ")} – resolve them on {pull.head}.</p>
        {:else}
          <p class="added">Merges without conflicts.</p>
        {/if}
        <p class="muted">
          {approvals} {approvals === 1 ? "approval" : "approvals"}{changes > 0 ? `, ${changes} asking for changes` : ""} of
          the head {head ? short(head) : ""}. A work's rules count only signed ones.
        </p>
        {#if writer && detail.compare && detail.compare.total > 0 && detail.compare.mergeable?.clean}
          <div class="row">
            <select bind:value={method} aria-label="How to merge">
              <option value="merge">Merge commit</option>
              <option value="squash">Squash into one commit</option>
            </select>
            <button onclick={merge} disabled={busy}>{busy ? "Merging…" : "Merge"}</button>
          </div>
        {/if}
      </section>
    {:else if pull.state === "merged"}
      <p class="panel">
        {pull.closed_by ?? "Someone"} merged it as
        <a class="mono" href={href([owner, name, "commit", pull.merge_commit ?? ""])}>{short(pull.merge_commit ?? "")}</a>.
      </p>
    {:else}
      <p class="panel muted">{pull.closed_by ?? "Someone"} closed it.</p>
    {/if}

    {#if mayChange()}
      <form class="stack" onsubmit={say}>
        <textarea bind:value={comment} rows="3" aria-label="Comment" placeholder="Say something"></textarea>
        <div class="row">
          <button type="submit">Comment</button>
          <span class="grow"></span>
          {#if (mine || writer) && pull.state === "open"}
            <button type="button" onclick={() => setState("closed")}>Close</button>
          {:else if (mine || writer) && pull.state === "closed"}
            <button type="button" onclick={() => setState("open")}>Open again</button>
          {/if}
        </div>
      </form>
      {#if work?.id && pull.state === "open"}
        <section class="panel stack">
          <h2>Signed in the work</h2>
          {#if pull.proposal}
            <p class="muted">Its proposal is <span class="mono">{pull.proposal.slice(7, 19)}</span> in the work's log.</p>
          {/if}
          {#if !seed}
            <p class="muted">
              Signed, a proposal and its reviews count for the work's rules. This browser has no key to sign with yet;
              its key stays here.
            </p>
            <div class="row"><button onclick={makeKey}>Make a key for this browser</button></div>
          {:else if key && !holder}
            <p class="muted">
              This browser's key is not a key of the work yet. It becomes one when it is signed in: a person's first
              key by a member of the work, any further one by the person from a device the work knows –
            </p>
            <pre class="command">{addKey}</pre>
            <div class="row">
              <button onclick={() => navigator.clipboard.writeText(addKey)}>Copy</button>
              <button onclick={loadWork}>Check again</button>
              <span class="grow"></span>
              <button onclick={forgetKey}>Forget this key</button>
            </div>
          {:else if holder && !signs}
            <p class="deleted">This browser holds a key of {holder}, not yours: it signs nothing here.</p>
            <div class="row"><button onclick={forgetKey}>Forget this key</button></div>
          {:else if signs}
            <p class="muted">This browser signs as {holder} (<span class="mono">{key?.key.slice(7, 19)}</span>).</p>
            {#if !pull.proposal && (mine || !session.accounts)}
              <p class="muted">Sign its proposal, so that signed reviews of it count.</p>
              <div class="row"><button onclick={propose} disabled={busy}>Sign the proposal</button></div>
            {:else if !pull.proposal}
              <p class="muted">Its author has not signed its proposal yet; until then, reviews are not signed.</p>
            {/if}
          {/if}
        </section>
      {/if}
      {#if pull.state === "open" && !mine && head}
        <h2>Review {short(head)}</h2>
        <form class="stack" onsubmit={judge}>
          <textarea bind:value={review} rows="3" aria-label="Review" placeholder="What you think"></textarea>
          <div class="row">
            <label><input type="radio" bind:group={verdict} value="comment" /> Comment</label>
            <label><input type="radio" bind:group={verdict} value="approve" /> Approve</label>
            <label><input type="radio" bind:group={verdict} value="changes" /> Ask for changes</label>
            {#if signs && pull.proposal}
              <label><input type="checkbox" bind:checked={signing} /> Sign it</label>
            {/if}
            <button type="submit">Send the review</button>
          </div>
        </form>
      {/if}
    {/if}
  {/if}
{/if}
