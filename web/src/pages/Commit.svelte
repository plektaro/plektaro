<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
<script lang="ts">
  import { api } from "../lib/api";
  import type { components } from "../lib/api-types";
  import { ago, short, when } from "../lib/format";
  import { href } from "../lib/router.svelte";
  import Diff from "./Diff.svelte";

  type CommitDiff = components["schemas"]["CommitDiffView"];

  let { owner, name, id }: { owner: string; name: string; id: string } = $props();

  let shown = $state<CommitDiff | null>(null);
  let error = $state("");

  async function load() {
    const { data, error: problem } = await api.GET("/api/v1/repos/{owner}/{name}/commits/{id}", {
      params: { path: { owner, name, id } },
    });
    shown = data ?? null;
    error = problem?.error ?? "";
  }

  load();
</script>

{#if error}
  <p class="error">{error}</p>
{:else if shown === null}
  <p class="muted">Loading…</p>
{:else}
  {@const commit = shown.commit}
  <section class="panel">
    <h2>{commit.summary || "(no message)"}</h2>
    {#if commit.body}<pre class="message">{commit.body}</pre>{/if}
    <p class="muted">
      {commit.author.name} &lt;{commit.author.email}&gt; wrote it
      <span title={when(commit.author.time)}>{ago(commit.author.time)}</span>
      {#if commit.committer.name !== commit.author.name || commit.committer.email !== commit.author.email}
        · {commit.committer.name} committed it <span title={when(commit.committer.time)}>{ago(commit.committer.time)}</span>
      {/if}
    </p>
    <p class="muted">
      Commit <span class="mono">{commit.id}</span>
      <a href={href([owner, name, "src"], { ref: commit.id })}>Browse the files</a>
    </p>
    {#if shown.former}
      <p class="muted">Before it came here it was <span class="mono">{shown.former}</span>.</p>
    {/if}
    {#if commit.parents.length > 0}
      <p class="muted">
        {commit.parents.length === 1 ? "Parent" : "Parents"}
        {#each commit.parents as parent, index (parent)}
          {index > 0 ? ", " : ""}<a class="mono" href={href([owner, name, "commit", parent])}>{short(parent)}</a>
        {/each}
        {#if commit.parents.length > 1}<span>– changes against the first</span>{/if}
      </p>
    {/if}
  </section>
  <Diff diff={shown.diff} />
{/if}
