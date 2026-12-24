<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
<script lang="ts">
  import { api } from "../lib/api";
  import type { components } from "../lib/api-types";
  import { ago, when } from "../lib/format";
  import { go, href, route } from "../lib/router.svelte";
  import { mayChange } from "../lib/session.svelte";
  import LabelChip from "./LabelChip.svelte";

  type IssueView = components["schemas"]["IssueView"];
  type LabelView = components["schemas"]["LabelView"];

  let { owner, name }: { owner: string; name: string } = $props();

  let issues = $state<IssueView[] | null>(null);
  let labels = $state<LabelView[]>([]);
  /** Whether every page is here. */
  let all = $state(true);
  let error = $state("");
  const which = $derived(route.query.get("state") ?? "open");
  const label = $derived(route.query.get("label"));
  const q = $derived(route.query.get("q"));
  const colors = $derived(new Map(labels.map((l) => [l.name, l])));

  /** The address of this list with something else chosen. */
  function at(change: Record<string, string | null>) {
    return href([owner, name, "issues"], { state: which === "open" ? null : which, label, q, ...change });
  }

  async function page(state: string, label: string | null, q: string | null, before?: number) {
    const query = { state, label: label ?? undefined, q: q ?? undefined, before };
    const { data, error: problem } = await api.GET("/api/v1/repos/{owner}/{name}/issues", {
      params: { path: { owner, name }, query },
    });
    error = problem?.error ?? "";
    all = (data?.length ?? 0) < 50;
    return data ?? [];
  }

  async function more() {
    issues = [...(issues ?? []), ...(await page(which, label, q, issues?.at(-1)?.number))];
  }

  function search(event: SubmitEvent) {
    event.preventDefault();
    const text = new FormData(event.currentTarget as HTMLFormElement).get("q");
    go(at({ q: String(text ?? "").trim() || null }));
  }

  $effect(() => {
    const asked = [which, label, q].join("\n");
    issues = null;
    page(which, label, q).then((found) => {
      // Another list may have been chosen meanwhile.
      if (asked === [which, label, q].join("\n")) issues = found;
    });
  });

  // svelte-ignore state_referenced_locally
  api
    .GET("/api/v1/repos/{owner}/{name}/labels", { params: { path: { owner, name } } })
    .then(({ data }) => (labels = data ?? []));
</script>

<nav class="row">
  {#each ["open", "closed", "all"] as state (state)}
    <a href={at({ state: state === "open" ? null : state })} class:strong={which === state}
      >{state[0]?.toUpperCase()}{state.slice(1)}</a
    >
  {/each}
  <form class="row" onsubmit={search}>
    {#key q}<input name="q" value={q ?? ""} placeholder="Search" aria-label="Search the issues" />{/key}
  </form>
  {#if labels.length > 0}
    <select
      value={label ?? ""}
      onchange={(event) => go(at({ label: event.currentTarget.value || null }))}
      aria-label="Label"
    >
      <option value="">Every label</option>
      {#each labels as l (l.name)}<option value={l.name}>{l.name}</option>{/each}
    </select>
  {/if}
  <span class="grow"></span>
  <a href={href([owner, name, "issues", "labels"])}>Labels</a>
  {#if mayChange()}<a class="button" href={href([owner, name, "issues", "new"])}>New issue</a>{/if}
</nav>

{#if error}
  <p class="error">{error}</p>
{:else if issues === null}
  <p class="muted">Loading…</p>
{:else if issues.length === 0}
  <p class="muted">No {which === "all" ? "" : `${which} `}issues{label || q ? " like that" : ""}.</p>
{:else}
  <ul class="list commits">
    {#each issues as issue (issue.number)}
      <li>
        <div>
          <a href={href([owner, name, "issues", String(issue.number)])}>{issue.title}</a>
          {#each issue.labels as l (l)}<LabelChip name={l} color={colors.get(l)?.color} />{/each}
          <div class="muted">
            #{issue.number} · {issue.author ?? "someone"} opened it
            <span title={when(issue.created)}>{ago(issue.created)}</span>
            {#if issue.comments > 0}· {issue.comments} {issue.comments === 1 ? "comment" : "comments"}{/if}
          </div>
        </div>
        <span class={`badge issue-${issue.state}`}>{issue.state}</span>
      </li>
    {/each}
  </ul>
  {#if !all}<button onclick={more}>More</button>{/if}
{/if}
