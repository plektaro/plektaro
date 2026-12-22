<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
<script lang="ts">
  import { api } from "../lib/api";
  import type { components } from "../lib/api-types";
  import { ago, when } from "../lib/format";

  type Token = components["schemas"]["RunnerTokenView"];

  let { owner }: { owner: string } = $props();

  let tokens = $state<Token[]>([]);
  /** The token just made: shown this once. */
  let made = $state("");
  let title = $state("");
  let deployments = $state(false);
  let error = $state("");

  async function load() {
    const { data, error: problem } = await api.GET("/api/v1/owners/{owner}/runners", { params: { path: { owner } } });
    tokens = data ?? [];
    if (problem) error = problem.error;
  }

  async function add(event: SubmitEvent) {
    event.preventDefault();
    const { data, error: problem } = await api.POST("/api/v1/owners/{owner}/runners", {
      params: { path: { owner } },
      body: { title, deployments },
    });
    error = problem?.error ?? "";
    made = data?.token ?? "";
    if (data) title = "";
    await load();
  }

  async function remove(id: string) {
    const { error: problem } = await api.DELETE("/api/v1/owners/{owner}/runners/{id}", {
      params: { path: { owner, id } },
    });
    error = problem?.error ?? "";
    made = "";
    await load();
  }

  load();
</script>

<h2>Runners</h2>
<p class="muted">
  Machines that run the jobs of {owner}'s repositories. Everyone who may push to one of them runs programs there.
</p>
{#if tokens.length > 0}
  <ul class="list">
    {#each tokens as token (token.id)}
      <li>
        <strong>{token.title}</strong>
        {#if token.deployments}<span class="badge">approved deployments only</span>{/if}
        <span class="muted">
          {#each token.runners as runner, i}{i ? ", " : ""}<span title={when(runner.last_seen)}
              >{runner.name} ({runner.capabilities.join(", ")}) – seen {ago(runner.last_seen)}</span
            >{:else}no runner uses it yet{/each}
        </span>
        <span class="grow"></span>
        <button onclick={() => remove(token.id)}>Remove</button>
      </li>
    {/each}
  </ul>
{/if}
<form class="row" onsubmit={add}>
  <input bind:value={title} placeholder="Title" aria-label="Title" maxlength="100" required />
  <label><input type="checkbox" bind:checked={deployments} /> Approved deployments only</label>
  <button type="submit">Make a token</button>
</form>
{#if made}
  <div class="panel stack">
    <p>The token, shown this once. On the machine that runs the jobs:</p>
    <pre>PLEKTARO_RUNNER_TOKEN={made} plektaro runner --server {location.origin}</pre>
  </div>
{/if}
{#if error}<p class="error">{error}</p>{/if}
