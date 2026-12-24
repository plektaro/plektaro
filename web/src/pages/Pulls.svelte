<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
<script lang="ts">
  import { api } from "../lib/api";
  import type { components } from "../lib/api-types";
  import { ago, when } from "../lib/format";
  import { href, route } from "../lib/router.svelte";

  type PullView = components["schemas"]["PullView"];

  let { owner, name, mayOpen }: { owner: string; name: string; mayOpen: boolean } = $props();

  let pulls = $state<PullView[] | null>(null);
  /** Whether every page is here. */
  let all = $state(true);
  let error = $state("");
  const shown = $derived(route.query.get("state") ?? "open");

  async function load(which: string) {
    pulls = null;
    const { data, error: problem } = await api.GET("/api/v1/repos/{owner}/{name}/pulls", {
      params: { path: { owner, name }, query: { state: which } },
    });
    pulls = data ?? [];
    all = pulls.length < 50;
    error = problem?.error ?? "";
  }

  async function more() {
    const { data, error: problem } = await api.GET("/api/v1/repos/{owner}/{name}/pulls", {
      params: { path: { owner, name }, query: { state: shown, before: pulls?.at(-1)?.number } },
    });
    pulls = [...(pulls ?? []), ...(data ?? [])];
    all = (data?.length ?? 0) < 50;
    error = problem?.error ?? "";
  }

  $effect(() => {
    load(shown);
  });
</script>

<nav class="row">
  {#each ["open", "merged", "closed", "all"] as which (which)}
    <a href={href([owner, name, "pulls"], { state: which === "open" ? null : which })} class:strong={shown === which}
      >{which[0]?.toUpperCase()}{which.slice(1)}</a
    >
  {/each}
  <span class="grow"></span>
  {#if mayOpen}<a class="button" href={href([owner, name, "compare"])}>New pull request</a>{/if}
</nav>

{#if error}
  <p class="error">{error}</p>
{:else if pulls === null}
  <p class="muted">Loading…</p>
{:else if pulls.length === 0}
  <p class="muted">No {shown === "all" ? "" : `${shown} `}pull requests.</p>
{:else}
  <ul class="list commits">
    {#each pulls as pull (pull.number)}
      <li>
        <div>
          <a href={href([owner, name, "pull", String(pull.number)])}>{pull.title}</a>
          <div class="muted">
            #{pull.number} · {pull.head} → {pull.base} · {pull.author ?? "someone"} opened it
            <span title={when(pull.created)}>{ago(pull.created)}</span>
          </div>
        </div>
        <span class={`badge state-${pull.state}`}>{pull.state}</span>
      </li>
    {/each}
  </ul>
  {#if !all}<button onclick={more}>More</button>{/if}
{/if}
