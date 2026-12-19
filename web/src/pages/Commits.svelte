<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
<script lang="ts">
  import { api } from "../lib/api";
  import type { components } from "../lib/api-types";
  import { ago, short, when } from "../lib/format";
  import { href, route } from "../lib/router.svelte";

  type CommitView = components["schemas"]["CommitView"];

  const PAGE = 30;

  let {
    owner,
    name,
    ref,
    path,
    linkRef,
  }: { owner: string; name: string; ref: string; path: string; linkRef: string | null } = $props();

  let commits = $state<CommitView[] | null>(null);
  let more = $state(false);
  let error = $state("");

  const page = $derived(Math.max(0, Number.parseInt(route.query.get("page") ?? "0", 10) || 0));

  function pageLink(to: number) {
    return href([owner, name, "commits"], { ref: linkRef, path: path || null, page: to || null });
  }

  async function load(ref: string, path: string, page: number) {
    commits = null;
    // One more than shown, to know whether there are older ones.
    const { data, error: problem } = await api.GET("/api/v1/repos/{owner}/{name}/commits", {
      params: { path: { owner, name }, query: { ref, path, skip: page * PAGE, limit: PAGE + 1 } },
    });
    error = problem?.error ?? "";
    more = (data?.length ?? 0) > PAGE;
    commits = (data ?? []).slice(0, PAGE);
  }

  $effect(() => {
    load(ref, path, page);
  });
</script>

{#if path}
  <p class="muted">
    Commits that changed <a href={href([owner, name, "src", ...path.split("/")], { ref: linkRef })}>{path}</a>
  </p>
{/if}

{#if error}
  <p class="error">{error}</p>
{:else if commits === null}
  <p class="muted">Loading…</p>
{:else}
  <ul class="list commits">
    {#each commits as commit (commit.id)}
      <li>
        <div>
          <a href={href([owner, name, "commit", commit.id])}>{commit.summary || "(no message)"}</a>
          <div class="muted">
            {commit.author.name} · <span title={when(commit.committer.time)}>{ago(commit.committer.time)}</span>
          </div>
        </div>
        <a class="mono" href={href([owner, name, "commit", commit.id])}>{short(commit.id)}</a>
      </li>
    {/each}
  </ul>
  <nav class="row">
    {#if page > 0}<a href={pageLink(page - 1)}>Newer</a>{/if}
    {#if more}<a href={pageLink(page + 1)}>Older</a>{/if}
  </nav>
{/if}
