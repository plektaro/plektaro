<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
<script lang="ts">
  import { api } from "../lib/api";
  import type { components } from "../lib/api-types";
  import { ago, short, when } from "../lib/format";
  import { go, href } from "../lib/router.svelte";

  type Run = components["schemas"]["JobRunView"];

  let { owner, name, mayStart }: { owner: string; name: string; mayStart: boolean } = $props();

  let runs = $state<Run[] | null>(null);
  let error = $state("");
  /** The jobs to start by hand at the ref that is chosen; the default branch first. */
  let startable = $state<components["schemas"]["StartableView"] | null>(null);
  let refs = $state<string[]>([]);
  let reference = $state("");
  let job = $state("");

  async function load() {
    const { data, error: problem } = await api.GET("/api/v1/repos/{owner}/{name}/runs", {
      params: { path: { owner, name } },
    });
    runs = data ?? null;
    error = problem?.error ?? "";
  }

  async function choose() {
    const { data } = await api.GET("/api/v1/repos/{owner}/{name}/startable", {
      params: { path: { owner, name }, query: reference ? { reference } : {} },
    });
    startable = data ?? null;
    reference = data?.reference ?? reference;
    if (!data?.jobs.includes(job)) job = data?.jobs[0] ?? "";
  }

  async function offer() {
    const { data } = await api.GET("/api/v1/repos/{owner}/{name}/refs", { params: { path: { owner, name } } });
    refs = [
      ...(data?.branches ?? []).map((branch) => `refs/heads/${branch.name}`),
      ...(data?.tags ?? []).map((tag) => `refs/tags/${tag.name}`),
    ];
    await choose();
  }

  async function start(event: SubmitEvent) {
    event.preventDefault();
    const { data, error: problem } = await api.POST("/api/v1/repos/{owner}/{name}/runs", {
      params: { path: { owner, name } },
      body: { job, reference },
    });
    error = problem?.error ?? "";
    if (data) go(href([owner, name, "runs", String(data.number)]));
  }

  load();
  // svelte-ignore state_referenced_locally
  if (mayStart) offer();
</script>

{#if error}<p class="error">{error}</p>{/if}
{#if startable && refs.length > 0}
  <form class="row" onsubmit={start}>
    <label>
      Start
      <select bind:value={job} aria-label="Job" disabled={startable.jobs.length === 0}>
        {#each startable.jobs as title (title)}<option>{title}</option>{:else}<option value="">no job</option>{/each}
      </select>
    </label>
    <label>
      at
      <select bind:value={reference} onchange={choose} aria-label="Branch or tag">
        {#each refs as full (full)}<option value={full}>{full.replace(/^refs\/(heads|tags)\//, "")}</option>{/each}
      </select>
    </label>
    <button type="submit" disabled={!job}>Start</button>
    {#if startable.jobs.length === 0}
      <span class="muted">Those with <span class="mono">on = ["manual"]</span> can be started here.</span>
    {/if}
  </form>
{/if}
{#if runs && runs.length > 0}
  <ul class="list">
    {#each runs as run (run.number)}
      <li>
        <a href={href([owner, name, "runs", String(run.number)])}>Run {run.number}</a>
        <span class="mono">{run.reference.replace(/^refs\/(heads|tags)\//, "")}</span>
        {#if run.pull != null}<a href={href([owner, name, "pull", String(run.pull)])}>pull request #{run.pull}</a>{/if}
        {#if run.superseded}<span class="badge job-cancelled" title="Its branch moved on">superseded</span>{/if}
        {#if run.event === "schedule"}<span class="badge" title="Minute, hour, day, month, weekday in UTC">{run.selected}</span>{/if}
        {#if run.event === "manual"}<span class="badge" title="Started by hand">{run.selected} by hand</span>{/if}
        <a class="mono" href={href([owner, name, "commit", run.commit])}>{short(run.commit)}</a>
        {#if run.error}<span class="badge job-failed">.plektaro/ci.toml</span>{/if}
        {#each run.jobs as job (job.title)}<span class={`badge job-${job.state}`}>{job.title}: {job.state}</span>{/each}
        <span class="grow"></span>
        <span class="muted" title={when(run.created)}>
          {run.event === "schedule" ? "schedule" : (run.by ?? "someone")}
          {ago(run.created)}
        </span>
      </li>
    {/each}
  </ul>
{:else if runs}
  <p class="panel muted">
    No runs yet. A push or a pull request starts the jobs that <span class="mono">.plektaro/ci.toml</span> names at its
    commit.
  </p>
{:else if !error}
  <p class="muted">Loading…</p>
{/if}
