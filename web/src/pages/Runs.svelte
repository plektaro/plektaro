<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
<script lang="ts">
  import { api } from "../lib/api";
  import type { components } from "../lib/api-types";
  import { ago, short, when } from "../lib/format";
  import { href } from "../lib/router.svelte";

  type Run = components["schemas"]["JobRunView"];

  let { owner, name }: { owner: string; name: string } = $props();

  let runs = $state<Run[] | null>(null);
  let error = $state("");

  async function load() {
    const { data, error: problem } = await api.GET("/api/v1/repos/{owner}/{name}/runs", {
      params: { path: { owner, name } },
    });
    runs = data ?? null;
    error = problem?.error ?? "";
  }

  load();
</script>

{#if error}<p class="error">{error}</p>{/if}
{#if runs && runs.length > 0}
  <ul class="list">
    {#each runs as run (run.number)}
      <li>
        <a href={href([owner, name, "runs", String(run.number)])}>Run {run.number}</a>
        <span class="mono">{run.reference.replace(/^refs\/(heads|tags)\//, "")}</span>
        {#if run.pull != null}<a href={href([owner, name, "pull", String(run.pull)])}>pull request #{run.pull}</a>{/if}
        {#if run.superseded}<span class="badge job-cancelled" title="Its branch moved on">superseded</span>{/if}
        <a class="mono" href={href([owner, name, "commit", run.commit])}>{short(run.commit)}</a>
        {#if run.error}<span class="badge job-failed">.plektaro/ci.toml</span>{/if}
        {#each run.jobs as job (job.title)}<span class={`badge job-${job.state}`}>{job.title}: {job.state}</span>{/each}
        <span class="grow"></span>
        <span class="muted" title={when(run.created)}>{run.by ?? "someone"} {ago(run.created)}</span>
      </li>
    {/each}
  </ul>
{:else if runs}
  <p class="panel muted">
    No jobs yet. A push or a pull request starts those that <span class="mono">.plektaro/ci.toml</span> names at its
    commit.
  </p>
{:else if !error}
  <p class="muted">Loading…</p>
{/if}
