<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
<script lang="ts">
  import { api } from "../lib/api";
  import type { components } from "../lib/api-types";
  import { ago, short } from "../lib/format";
  import { go, href, route } from "../lib/router.svelte";
  import Diff from "./Diff.svelte";

  type Refs = components["schemas"]["RefsView"];
  type CompareView = components["schemas"]["CompareView"];

  let { owner, name, refs, mayOpen }: { owner: string; name: string; refs: Refs; mayOpen: boolean } = $props();

  const base = $derived(route.query.get("base") ?? refs.default ?? "");
  const head = $derived(route.query.get("head") ?? refs.branches.find((b) => b.name !== base)?.name ?? "");

  /** Tags and commits can be compared, too, by the address; only branches make a pull request. */
  const branches = $derived([base, head].every((name) => refs.branches.some((b) => b.name === name)));

  let compared = $state<CompareView | null>(null);
  let error = $state("");
  let title = $state("");
  let body = $state("");

  function choose(which: "base" | "head", value: string) {
    go(href([owner, name, "compare"], { base: which === "base" ? value : base, head: which === "head" ? value : head }), true);
  }

  async function load(base: string, head: string) {
    compared = null;
    error = "";
    if (!base || !head || base === head) return;
    const { data, error: problem } = await api.GET("/api/v1/repos/{owner}/{name}/compare", {
      params: { path: { owner, name }, query: { base, head } },
    });
    compared = data ?? null;
    error = problem?.error ?? "";
    // One commit names the pull request; more, its branch.
    if (data) title = data.commits.length === 1 ? (data.commits[0]?.summary ?? head) : head;
  }

  async function open(event: SubmitEvent) {
    event.preventDefault();
    const { data, error: problem } = await api.POST("/api/v1/repos/{owner}/{name}/pulls", {
      params: { path: { owner, name } },
      body: { title, body, base, head },
    });
    error = problem?.error ?? "";
    if (data) go(href([owner, name, "pull", String(data.number)]));
  }

  $effect(() => {
    load(base, head);
  });
</script>

<h2>{branches || !head ? "Compare and open a pull request" : "Compare"}</h2>
<div class="row">
  <label>Into
    <select value={base} onchange={(e) => choose("base", e.currentTarget.value)} aria-label="Base">
      {#if !refs.branches.some((b) => b.name === base)}<option value={base}>{base}</option>{/if}
      {#each refs.branches as branch (branch.name)}<option value={branch.name}>{branch.name}</option>{/each}
    </select>
  </label>
  <span>←</span>
  <label>from
    <select value={head} onchange={(e) => choose("head", e.currentTarget.value)} aria-label="Head">
      {#if !refs.branches.some((b) => b.name === head)}<option value={head}>{head}</option>{/if}
      {#each refs.branches as branch (branch.name)}<option value={branch.name}>{branch.name}</option>{/each}
    </select>
  </label>
</div>

{#if base === head}
  <p class="muted">Choose two different branches.</p>
{:else if error && !compared}
  <p class="error">{error}</p>
{:else if compared === null}
  <p class="muted">Loading…</p>
{:else if compared.total === 0}
  <p class="panel">{head} has nothing that {base} lacks.</p>
{:else}
  {#if branches}<p class={compared.mergeable?.clean ? "added" : "deleted"}>
    {compared.mergeable?.clean
      ? "Merges without conflicts."
      : `Conflicts in ${compared.mergeable?.conflicts.join(", ")} – it can be opened, but not merged as it is.`}
  </p>{/if}
  {#if mayOpen && branches}
    <form class="panel stack" onsubmit={open}>
      <input bind:value={title} aria-label="Title" placeholder="Title" required />
      <textarea bind:value={body} rows="5" aria-label="Description" placeholder="What it does, and why"></textarea>
      <div class="row"><button type="submit">Open the pull request</button></div>
      {#if error}<p class="error">{error}</p>{/if}
    </form>
  {/if}
  <h2>{compared.total} {compared.total === 1 ? "commit" : "commits"}</h2>
  <ul class="list commits">
    {#each compared.commits as commit (commit.id)}
      <li>
        <span><a href={href([owner, name, "commit", commit.id])}>{commit.summary}</a>
          <span class="muted">{commit.author.name} · {ago(commit.committer.time)}</span></span>
        <span class="mono">{short(commit.id)}</span>
      </li>
    {/each}
  </ul>
  {#if compared.diff}<Diff diff={compared.diff} />{/if}
{/if}
