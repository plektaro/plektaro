<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
<script lang="ts">
  import { api } from "../lib/api";
  import type { components } from "../lib/api-types";
  import { ago, when } from "../lib/format";
  import { go, href } from "../lib/router.svelte";
  import { mayChange, session } from "../lib/session.svelte";
  import LabelChip from "./LabelChip.svelte";
  import LabelPicker from "./LabelPicker.svelte";
  import Text from "./Text.svelte";

  type State = components["schemas"]["IssueStateView"];

  let { owner, name, number }: { owner: string; name: string; number: number } = $props();

  let detail = $state<components["schemas"]["IssueDetailView"] | null>(null);
  let colors = $state(new Map<string, string>());
  let error = $state("");
  let comment = $state("");
  let editing = $state(false);
  let title = $state("");
  let body = $state("");
  let labels = $state<string[]>([]);

  const issue = $derived(detail?.issue ?? null);
  const writer = $derived(detail?.permission === "write" || detail?.permission === "admin");
  const mine = $derived(!!session.user && issue?.author === session.user.handle);

  function at() {
    return { params: { path: { owner, name, number } } };
  }

  async function load() {
    const { data, error: problem, response } = await api.GET("/api/v1/repos/{owner}/{name}/issues/{number}", at());
    if (response.status === 404 && !detail) {
      // Issues and pull requests share their numbers, and a text says only `#12`.
      const pull = await api.GET("/api/v1/repos/{owner}/{name}/pulls/{number}", at());
      if (pull.data) return go(href([owner, name, "pull", String(number)]), true);
    }
    detail = data ?? null;
    error = problem?.error ?? "";
  }

  async function change(what: components["schemas"]["IssueChangeView"]) {
    const { error: problem } = await api.PATCH("/api/v1/repos/{owner}/{name}/issues/{number}", { ...at(), body: what });
    await load();
    if (problem) error = problem.error;
    return !problem;
  }

  function edit() {
    if (!issue) return;
    ({ title, body } = issue);
    labels = [...issue.labels];
    editing = true;
  }

  async function save(event: SubmitEvent) {
    event.preventDefault();
    if (await change({ title, body, ...(writer ? { labels } : {}) })) editing = false;
  }

  /** Says what is written, if something is. */
  async function say() {
    if (!comment.trim()) return true;
    const { error: problem } = await api.POST("/api/v1/repos/{owner}/{name}/issues/{number}/comments", {
      ...at(),
      body: { body: comment },
    });
    if (!problem) comment = "";
    await load();
    if (problem) error = problem.error;
    return !problem;
  }

  async function setState(state: State) {
    if (await say()) await change({ state });
  }

  load();
  // svelte-ignore state_referenced_locally
  api
    .GET("/api/v1/repos/{owner}/{name}/labels", { params: { path: { owner, name } } })
    .then(({ data }) => (colors = new Map(data?.map((l) => [l.name, l.color]))));
</script>

{#if issue}
  {#if editing}
    <form class="stack" onsubmit={save}>
      <input bind:value={title} aria-label="Title" maxlength="256" required />
      <textarea bind:value={body} rows="8" aria-label="Description"></textarea>
      {#if writer}<LabelPicker {owner} {name} bind:chosen={labels} />{/if}
      <div class="row">
        <button type="submit">Save</button>
        <button type="button" onclick={() => (editing = false)}>Cancel</button>
      </div>
    </form>
  {:else}
    <div class="row">
      <h2>{issue.title} <span class="muted">#{issue.number}</span></h2>
      <span class="grow"></span>
      {#if mine || writer}<button onclick={edit}>Edit</button>{/if}
    </div>
    <p class="row">
      <span class={`badge issue-${issue.state}`}>{issue.state}</span>
      {#each issue.labels as label (label)}<LabelChip name={label} color={colors.get(label)} />{/each}
      <span class="muted">
        {issue.author ?? "someone"} opened it <span title={when(issue.created)}>{ago(issue.created)}</span>
        {#if issue.state !== "open"}· {issue.closed_by ?? "someone"} closed it{/if}
      </span>
    </p>
    {#if issue.body}<section class="panel"><Text {owner} {name} text={issue.body} /></section>{/if}
  {/if}

  {#each detail?.comments ?? [] as said (said.id)}
    <div class="panel">
      <strong>{said.author ?? "someone"}</strong>
      <span class="muted" title={when(said.created)}>{ago(said.created)}</span>
      <Text {owner} {name} text={said.body} />
    </div>
  {/each}

  {#if mayChange()}
    <form
      class="stack"
      onsubmit={(event) => {
        event.preventDefault();
        say();
      }}
    >
      <textarea bind:value={comment} rows="3" aria-label="Comment" placeholder="Say something"></textarea>
      <div class="row">
        <button type="submit">Comment</button>
        <span class="grow"></span>
        {#if mine || writer}
          {#if issue.state === "open"}
            <button type="button" onclick={() => setState("done")}>Close as done</button>
            <button type="button" onclick={() => setState("dropped")}>Close as dropped</button>
          {:else}
            <button type="button" onclick={() => setState("open")}>Open again</button>
          {/if}
        {/if}
      </div>
    </form>
  {/if}
{:else if !error}
  <p class="muted">Loading…</p>
{/if}
{#if error}<p class="error">{error}</p>{/if}
