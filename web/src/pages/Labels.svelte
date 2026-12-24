<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
<script lang="ts">
  import { api } from "../lib/api";
  import type { components } from "../lib/api-types";
  import { href } from "../lib/router.svelte";
  import LabelChip from "./LabelChip.svelte";

  type LabelView = components["schemas"]["LabelView"];

  let { owner, name, mayEdit }: { owner: string; name: string; mayEdit: boolean } = $props();

  let labels = $state<LabelView[] | null>(null);
  let label = $state("");
  let color = $state("#4c9bff");
  let description = $state("");
  let error = $state("");

  async function load() {
    const { data, error: problem } = await api.GET("/api/v1/repos/{owner}/{name}/labels", {
      params: { path: { owner, name } },
    });
    labels = data ?? [];
    if (problem) error = problem.error;
  }

  async function set(event: SubmitEvent) {
    event.preventDefault();
    const { error: problem } = await api.PUT("/api/v1/repos/{owner}/{name}/labels/{label}", {
      params: { path: { owner, name, label } },
      body: { color: color.replace("#", ""), description },
    });
    error = problem?.error ?? "";
    if (!problem) label = description = "";
    await load();
  }

  async function remove(label: string) {
    const { error: problem } = await api.DELETE("/api/v1/repos/{owner}/{name}/labels/{label}", {
      params: { path: { owner, name, label } },
    });
    error = problem?.error ?? "";
    await load();
  }

  function edit(chosen: LabelView) {
    label = chosen.name;
    color = `#${chosen.color}`;
    description = chosen.description;
  }

  load();
</script>

<h2>Labels</h2>
{#if labels?.length}
  <ul class="list">
    {#each labels as l (l.name)}
      <li>
        <a href={href([owner, name, "issues"], { label: l.name })}><LabelChip name={l.name} color={l.color} /></a>
        <span class="muted">{l.description}</span>
        <span class="grow"></span>
        {#if mayEdit}
          <button onclick={() => edit(l)}>Edit</button>
          <button onclick={() => remove(l.name)}>Remove</button>
        {/if}
      </li>
    {/each}
  </ul>
{:else if labels}
  <p class="muted">No labels yet.</p>
{/if}
{#if mayEdit}
  <form class="row" onsubmit={set}>
    <input bind:value={label} placeholder="Name" aria-label="Name" maxlength="50" required />
    <input type="color" bind:value={color} aria-label="Colour" />
    <input bind:value={description} placeholder="What it is for" aria-label="Description" maxlength="200" />
    <button type="submit">Set</button>
  </form>
{/if}
{#if error}<p class="error">{error}</p>{/if}
