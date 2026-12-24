<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
<script lang="ts">
  import { api } from "../lib/api";
  import { go, href } from "../lib/router.svelte";
  import { mayChange } from "../lib/session.svelte";
  import LabelPicker from "./LabelPicker.svelte";

  let { owner, name, mayLabel }: { owner: string; name: string; mayLabel: boolean } = $props();

  let title = $state("");
  let body = $state("");
  let labels = $state<string[]>([]);
  let error = $state("");

  async function open(event: SubmitEvent) {
    event.preventDefault();
    const { data, error: problem } = await api.POST("/api/v1/repos/{owner}/{name}/issues", {
      params: { path: { owner, name } },
      body: { title, body, labels },
    });
    error = problem?.error ?? "";
    if (data) go(href([owner, name, "issues", String(data.number)]));
  }
</script>

<h2>New issue</h2>
{#if mayChange()}
  <form class="stack" onsubmit={open}>
    <input bind:value={title} aria-label="Title" placeholder="What it is about" maxlength="256" required />
    <textarea bind:value={body} rows="8" aria-label="Description" placeholder="What happens, and what should"
    ></textarea>
    {#if mayLabel}<LabelPicker {owner} {name} bind:chosen={labels} />{/if}
    <div class="row"><button type="submit">Open the issue</button></div>
    {#if error}<p class="error">{error}</p>{/if}
  </form>
{:else}
  <p class="panel muted">Log in to open an issue.</p>
{/if}
