<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
<script lang="ts">
  import { api } from "../lib/api";
  import type { components } from "../lib/api-types";
  import { href } from "../lib/router.svelte";
  import { session } from "../lib/session.svelte";
  import Secrets from "./Secrets.svelte";

  type Repo = components["schemas"]["RepoView"];
  type Collaborator = components["schemas"]["CollaboratorView"];
  type Permission = components["schemas"]["PermissionView"];

  let { owner, name, repo, changed }: { owner: string; name: string; repo: Repo; changed: () => void } = $props();

  let collaborators = $state<Collaborator[] | null>(null);
  let handle = $state("");
  let permission = $state<Permission>("read");
  let error = $state("");

  async function load() {
    const { data, error: problem } = await api.GET("/api/v1/repos/{owner}/{name}/collaborators", {
      params: { path: { owner, name } },
    });
    collaborators = data ?? null;
    error = problem?.error ?? "";
  }

  async function visibility(secret: boolean) {
    const { error: problem } = await api.PATCH("/api/v1/repos/{owner}/{name}", {
      params: { path: { owner, name } },
      body: { private: secret },
    });
    error = problem?.error ?? "";
    changed();
  }

  async function grant(event: SubmitEvent) {
    event.preventDefault();
    const { error: problem } = await api.PUT("/api/v1/repos/{owner}/{name}/collaborators/{handle}", {
      params: { path: { owner, name, handle } },
      body: { permission },
    });
    error = problem?.error ?? "";
    if (!problem) handle = "";
    await load();
  }

  async function revoke(who: string) {
    const { error: problem } = await api.DELETE("/api/v1/repos/{owner}/{name}/collaborators/{handle}", {
      params: { path: { owner, name, handle: who } },
    });
    error = problem?.error ?? "";
    await load();
  }

  // A server without accounts has no private repositories and no collaborators.
  // svelte-ignore state_referenced_locally
  if (session.accounts) load();
</script>

{#if session.accounts}
<h2>Who sees it</h2>
<div class="panel row">
  {#if repo.private}
    <span>Private: only those with a permission on it see it.</span>
    <span class="grow"></span>
    <button onclick={() => visibility(false)}>Make it public</button>
  {:else}
    <span>Public: everyone may read it.</span>
    <span class="grow"></span>
    <button onclick={() => visibility(true)}>Make it private</button>
  {/if}
</div>

<h2>Collaborators</h2>
<p class="muted">
  People with a permission of their own. Owners and members of an organisation, and its teams, are set on the
  <a href={href([owner])}>organisation's page</a>.
</p>
{#if collaborators && collaborators.length > 0}
  <ul class="list">
    {#each collaborators as collaborator (collaborator.handle)}
      <li>
        <a href={href([collaborator.handle])}>{collaborator.handle}</a>
        <span class="badge">{collaborator.permission}</span>
        <span class="grow"></span>
        <button onclick={() => revoke(collaborator.handle)}>Remove</button>
      </li>
    {/each}
  </ul>
{/if}
<form class="row" onsubmit={grant}>
  <input bind:value={handle} placeholder="Handle" aria-label="Handle" required />
  <select bind:value={permission} aria-label="Permission">
    <option value="read">Read</option>
    <option value="write">Write</option>
    <option value="admin">Admin</option>
  </select>
  <button type="submit">Add</button>
</form>
{#if error}<p class="error">{error}</p>{/if}
{/if}

<Secrets {owner} {name} />
