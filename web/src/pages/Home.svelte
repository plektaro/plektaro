<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
<script lang="ts">
  import { api } from "../lib/api";
  import type { components } from "../lib/api-types";
  import { go, href } from "../lib/router.svelte";
  import { mayChange, session } from "../lib/session.svelte";
  import RepoList from "./RepoList.svelte";

  type Repo = components["schemas"]["RepoView"];

  let repos = $state<Repo[] | null>(null);
  /** Where the caller may make repositories: themself and their organisations. */
  let owners = $state<string[]>([]);
  let owner = $state(session.user?.handle ?? "");
  let name = $state("");
  let secret = $state(false);
  let error = $state("");

  async function load() {
    const { data, error: problem } = await api.GET("/api/v1/repos");
    repos = data ?? [];
    error = problem?.error ?? "";
    if (session.user) {
      const { data: orgs } = await api.GET("/api/v1/user/orgs");
      owners = [session.user.handle, ...(orgs ?? []).map((org) => org.handle)];
    }
  }

  async function create(event: SubmitEvent) {
    event.preventDefault();
    const body = { owner, name, private: secret };
    const { data, error: problem } = await api.POST("/api/v1/repos", { body });
    error = problem?.error ?? "";
    if (data) go(href([data.owner, data.name]));
  }

  load();
</script>

<h1>Repositories</h1>
{#if repos === null}
  <p class="muted">Loading…</p>
{:else if repos.length === 0}
  <p class="muted">No repositories {session.accounts && !session.user ? "you may see " : ""}yet.</p>
{:else}
  <RepoList {repos} />
{/if}

{#if mayChange()}
  <h2>A new repository</h2>
  <form class="row" onsubmit={create}>
    {#if owners.length > 0}
      <select bind:value={owner} aria-label="Owner">
        {#each owners as handle (handle)}<option value={handle}>{handle}</option>{/each}
      </select>
    {:else}
      <input bind:value={owner} placeholder="Owner" aria-label="Owner" required />
    {/if}
    <span>/</span>
    <input bind:value={name} placeholder="Name" aria-label="Name" required />
    {#if session.accounts}
      <label><input type="checkbox" bind:checked={secret} /> Private</label>
    {/if}
    <button type="submit">Make it</button>
  </form>
{/if}
{#if error}<p class="error">{error}</p>{/if}
