<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
<script lang="ts">
  import { onDestroy } from "svelte";
  import { api } from "../lib/api";
  import type { components } from "../lib/api-types";
  import { ago, short, size, when } from "../lib/format";
  import { go, href } from "../lib/router.svelte";
  import SharedJob from "./SharedJob.svelte";

  type Run = components["schemas"]["JobRunView"];
  type Job = components["schemas"]["JobView"];
  type Line = components["schemas"]["LogLineView"];

  let { owner, name, number, mayStart }: { owner: string; name: string; number: number; mayStart: boolean } = $props();

  let run = $state<Run | null>(null);
  let logs = $state<Record<string, Line[]>>({});
  /** The jobs whose log is shown. */
  let shown = $state<string[]>([]);
  let error = $state("");
  let gone = false;

  const states: Record<Job["state"], string> = {
    blocked: "waits for other jobs",
    waiting: "waits for approval",
    ready: "waits for a runner",
    running: "running",
    done: "done",
    failed: "failed",
    cancelled: "cancelled",
    skipped: "skipped",
  };
  const over = $derived(run?.jobs.every((job) => ["done", "failed", "cancelled", "skipped"].includes(job.state)) ?? false);

  function at() {
    return { params: { path: { owner, name, number } } };
  }

  /** The lines of a shown job's log that are not here yet. */
  async function more(title: string) {
    for (;;) {
      const lines = logs[title] ?? [];
      const { data } = await api.GET("/api/v1/repos/{owner}/{name}/runs/{number}/jobs/{job}/log", {
        params: { path: { owner, name, number, job: title }, query: { after: lines.at(-1)?.seq ?? 0 } },
      });
      if (!data?.length) return;
      logs[title] = [...lines, ...data];
    }
  }

  async function load() {
    const { data, error: problem } = await api.GET("/api/v1/repos/{owner}/{name}/runs/{number}", at());
    if (data) run = data;
    error = problem?.error ?? "";
    for (const title of shown) await more(title);
  }

  /** Looks again while something may still happen. */
  async function follow() {
    while (!gone) {
      await load();
      if (over || !run) return;
      await new Promise((later) => setTimeout(later, 2000));
    }
  }

  async function toggle(title: string) {
    if (shown.includes(title)) shown = shown.filter((other) => other !== title);
    else {
      shown = [...shown, title];
      await more(title);
    }
  }

  async function again() {
    const { data, error: problem } = await api.POST("/api/v1/repos/{owner}/{name}/runs/{number}/again", at());
    error = problem?.error ?? "";
    if (data) go(href([owner, name, "runs", String(data.number)]));
  }

  async function cancel() {
    const { data, error: problem } = await api.POST("/api/v1/repos/{owner}/{name}/runs/{number}/cancel", at());
    error = problem?.error ?? "";
    if (data) run = data;
  }

  /** Where a file a job built is fetched. */
  function file(job: string, result: string) {
    const path = ["repos", owner, name, "runs", String(number), "jobs", job, "results", result];
    return `/api/v1/${path.map(encodeURIComponent).join("/")}`;
  }

  function took(job: Job) {
    return job.started && job.finished ? `${job.finished - job.started} s` : "";
  }

  onDestroy(() => (gone = true));
  follow();
</script>

{#if error}<p class="error">{error}</p>{/if}
{#if run}
  <div class="row">
    <h2>Run {run.number}</h2>
    <span class="mono">{run.reference.replace(/^refs\/(heads|tags)\//, "")}</span>
    {#if run.pull != null}<a href={href([owner, name, "pull", String(run.pull)])}>pull request #{run.pull}</a>{/if}
    {#if run.superseded}<span class="badge job-cancelled" title="Its branch moved on">superseded</span>{/if}
    <a class="mono" href={href([owner, name, "commit", run.commit])}>{short(run.commit)}</a>
    {#if run.event === "schedule"}<span class="badge" title="Minute, hour, day, month, weekday in UTC">{run.selected}</span>{/if}
    {#if run.event === "manual"}<span class="badge" title="Started by hand">{run.selected} by hand</span>{/if}
    <span class="muted" title={when(run.created)}>
      {run.event === "schedule" ? "schedule" : (run.by ?? "someone")}
      {ago(run.created)}
    </span>
    <span class="grow"></span>
    {#if mayStart && over}<button onclick={again}>Run again</button>{/if}
    {#if mayStart && !over}<button onclick={cancel}>Stop</button>{/if}
  </div>
  {#if run.error}<p class="error">{run.error}</p>{/if}
  {#each run.jobs as job (job.title)}
    <section class="panel stack">
      <div class="row">
        <strong>{job.title}</strong>
        <span class={`badge job-${job.state}`}>{states[job.state]}</span>
        {#if job.environment}
          <a href={href([owner, name, "deployments"])}>deploys to {job.environment}</a>
        {/if}
        {#if job.shared}<SharedJob shared={job.shared} />{/if}
        <span class="grow"></span>
        <span class="muted">{took(job)}</span>
        {#if job.started}
          <button onclick={() => toggle(job.title)} aria-expanded={shown.includes(job.title)}>
            {shown.includes(job.title) ? "Hide the log" : "Show the log"}
          </button>
        {/if}
      </div>
      {#if job.error}<p class="error">{job.error}</p>{/if}
      {#if job.results.length > 0}
        <ul class="list" aria-label={`Files ${job.title} built`}>
          {#each job.results as result (result.name)}
            <li>
              {#if result.removed}
                <span class="muted">{result.name} – removed, its time was over</span>
              {:else}
                <a class="mono" href={file(job.title, result.name)} download={result.name}>{result.name}</a>
              {/if}
              <span class="muted">{size(result.size)}</span>
              <span class="muted mono digest" title="SHA-256">{result.sha256}</span>
            </li>
          {/each}
        </ul>
      {/if}
      {#if shown.includes(job.title)}
        <pre class="job-log">{#each logs[job.title] ?? [] as line (line.seq)}<span class={`from-${line.stream}`}>{line.text}
</span>{:else}<span class="from-event">Nothing yet.</span>{/each}</pre>
      {/if}
    </section>
  {/each}
{:else if !error}
  <p class="muted">Loading…</p>
{/if}
