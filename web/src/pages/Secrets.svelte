<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
<script lang="ts">
  import { api } from "../lib/api";
  import type { components } from "../lib/api-types";
  import { ago, when } from "../lib/format";

  type Secret = components["schemas"]["SecretView"];

  let { owner, name }: { owner: string; name: string } = $props();

  let secrets = $state<Secret[]>([]);
  let environments = $state<string[]>([]);
  let environment = $state("");
  let title = $state("");
  let value = $state("");
  let error = $state("");

  async function load() {
    const at = { params: { path: { owner, name } } };
    const found = await api.GET("/api/v1/repos/{owner}/{name}/secrets", at);
    secrets = found.data ?? [];
    if (found.error) error = found.error.error;
    const deployments = await api.GET("/api/v1/repos/{owner}/{name}/deployments", at);
    environments = deployments.data?.environments.map((e) => e.name) ?? [];
    environment ||= environments[0] ?? "";
  }

  async function set(event: SubmitEvent) {
    event.preventDefault();
    const { error: problem } = await api.PUT("/api/v1/repos/{owner}/{name}/secrets/{environment}/{secret}", {
      params: { path: { owner, name, environment, secret: title } },
      body: { value },
    });
    error = problem?.error ?? "";
    if (!problem) title = value = "";
    await load();
  }

  async function remove(secret: Secret) {
    const { error: problem } = await api.DELETE("/api/v1/repos/{owner}/{name}/secrets/{environment}/{secret}", {
      params: { path: { owner, name, environment: secret.environment, secret: secret.name } },
    });
    error = problem?.error ?? "";
    await load();
  }

  load();
</script>

<h2>Secrets</h2>
<p class="muted">
  A job that deploys gets the secrets of its environment once the deployment is approved. No one can read them back here.
</p>
{#if secrets.length > 0}
  <ul class="list">
    {#each secrets as secret (`${secret.environment}/${secret.name}`)}
      <li>
        <span class="mono">{secret.name}</span>
        <span class="badge">{secret.environment}</span>
        <span class="grow"></span>
        <span class="muted" title={when(secret.updated)}>set {ago(secret.updated)}</span>
        <button onclick={() => remove(secret)}>Remove</button>
      </li>
    {/each}
  </ul>
{/if}
{#if environments.length > 0}
  <form class="stack" onsubmit={set}>
    <div class="row">
      <select bind:value={environment} aria-label="Environment">
        {#each environments as e (e)}<option value={e}>{e}</option>{/each}
      </select>
      <input bind:value={title} placeholder="NAME" aria-label="Name" pattern="[A-Za-z_][A-Za-z0-9_]*" required />
      <button type="submit">Set</button>
    </div>
    <textarea bind:value rows="3" placeholder="Value" aria-label="Value" autocomplete="off" spellcheck="false" required
    ></textarea>
  </form>
{:else}
  <p class="muted">The rules of this repository's work name no environments.</p>
{/if}
{#if error}<p class="error">{error}</p>{/if}
